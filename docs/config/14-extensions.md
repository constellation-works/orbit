# Experiments, workspace seeding, and plugins

## `[experiments]` — experiments over agent treatments

An experiment compares a control arm against one or more treatment arms, each an overlay of instructions, skills, tools, crew, allowlisted config or crew memory ([design](../design/experiments/1_overview.md)). An operator defines it with `orbit experiment create`, edits it only while it is a draft, and moves it through `start`, `pause`, `resume`, `reweight`, `conclude` or `abandon`; each change is an event with its actor, time and reason, listed by `orbit experiment show`. Agents may show and list experiments but not change them. An operator dashboard session can also create, edit, start, pause and resume experiments on Analytics › Experiments (`POST /api/diagnostics/experiments`, `PATCH /api/diagnostics/experiments/<id>`, and `POST /api/diagnostics/experiments/<id>/start`, `.../pause` or `.../resume`). These routes call the same create, update, start, pause and resume as the CLI, so the rules on this page and their refusal messages apply unchanged. The form offers only `experiments.config_keys` for config overlays and the configured crews for crew pools, and every write records actor `dashboard` with the given reason. `experiments.enabled` false or three experiments already running is answered as HTTP 409 with core's message.

| Key | Default | What it does |
|---|---|---|
| `experiments.enabled` | `false` | Allow experiments to start in this workspace. While false, new assignments are disabled and `start` is refused with an error naming this key; drafts can still be defined, edited, shown and abandoned. |
| `experiments.config_keys` | `[]` | **Advanced.** Config keys an arm's `config` overlay may set. A key must also be on the typed code allowlist below. `start` refuses unknown keys, keys absent from either list, and values of the wrong type or outside their bounds. The default allows no config overlay. |

```toml
[experiments]
enabled = true
```

At most 3 experiments run at once in a workspace: `start` and `resume` are refused while that many are running, and a paused experiment does not count. A readout gives a verdict only when at least 0.9 of each treatment arm's settled tasks received its treatment (every role its instructions, skills or tools target ran with the overlay and finished successfully); below it the verdict is `withheld`, with the reason `arm <arm> treatment delivered on <n>/<m> runs`. Both are fixed [ORB-22808]; `experiments.max_running` and `experiments.min_delivered_rate` are [deprecated](15-validation.md#validation-and-errors).

At a task's first delivery admission, running experiments (shadow or live) match complexity, task type, all included tags, no excluded tags and origin. The draw uses the leading eight bytes (big-endian) of `sha256("<salt>:<experiment_id>:<task_id>")` modulo the total active arm weight, walked in arm declaration order. The historical arm and segment survive retries, reweights and experiment conclusion. Historical enrollment is separate from fresh execution authority: concluded or abandoned experiments apply no overlay to a fresh admission. Already admitted owner runs and claim receipts retain their captured treatment, including on resume, except crew memory: a captured memory block is delivered only while a running experiment has a memory arm (see Crew memory below). Paused experiments and retired arms keep their existing-assignment behavior. Later admissions do not reconsider an initially ineligible task, even after an edit makes it match, except that the v70 upgrade reopens every admission-only record once. This includes records from enabled admissions that matched no population, because the stored rows do not distinguish those from rows written while experiments were disabled; rows with an assignment or exclusion stay final. An admission while `experiments.enabled` is false records nothing, so the task's first admission after enabling is its first. Overlapping surfaces are reserved across all arms, including control; later experiments record `surface_conflict` exclusions. A task with an explicit crew (`crew_source: explicit`) is recorded with `explicit_crew` and no arm in an experiment whose arms overlay the crew surface, because every arm would run its explicit crew. An operator can force this `explicit_crew` exclusion into an arm with `orbit.experiment.assign`; that replaces only this exclusion, while an existing arm assignment or another exclusion for the experiment remains sticky and conflicting experiment surfaces still refuse the force. On a fresh admission, a force supersedes an older task pin, while a later audited explicit task crew change or an explicit run crew wins. Assignment and crew-change timestamps determine ordering, with force winning an exact tie. A pin without a recoverable timestamp supersedes ordinary enrollment but does not displace a force. A crew override suppresses the whole crew-bearing arm for that admission, leaving historical rows unchanged; the capture records `live: false` and `crew_selection.experiment_suppressions` records the intended digest and actual crew. A `shadow` experiment records assignments and applies nothing.

A `live` experiment applies its arm's instructions, skills, tools, crew pool and allowed config values. `start` refuses, in either mode, an instruction file or skill bundle missing or inadmissible at the workspace's current base (its base branch as last fetched from `origin`, else the local branch), an unsupported skill provider, an added tool that is not a registered, agent-facing, enabled tool named exactly, an added run-bound tool (`orbit.memory.show`, `orbit.memory.write` or `orbit.memory.propose`, which only the runs Orbit starts for it are served), and a removed tool that is unknown or that the agent handoff contract needs (`orbit.task.show`, `orbit.task.update`, `orbit.task.artifact` action `put`).

A crew overlay is `{"crew":{"pool":[{"crew":"sol","weight":1},{"crew":"astra","weight":2}]}}`. It replaces the task's normal admission pool, including a crew assigned at task creation. `start` checks that every member exists and is enabled; crews have no per-complexity restrictions, so each may run every tier in the population. Admission still filters members by executor host support and run allowlists. Weekly usage pressure still weighs the pool. Provider holds and limits still apply, including the existing complexity-pool fallback. `crew_selection` records the pool, weights and overlay digest; a changed draw records `deviation` with the intended crew, actual crew and reason. An explicit run crew remains authoritative, recorded with source `explicit`. When treatment selects the crew, write-back records it on `task.crew` as `experiment:<id>/<arm>`. An override retains its own admission provenance rather than being attributed to the experiment; the immutable assignment remains available to intention-to-treat analysis. Claimed leaves freeze the follower's draw and its evidence in pipeline state's `crew_selection` before dispatch. An arm without a crew overlay keeps ordinary routing.

The current typed config allowlist is:

| Key | JSON type and bounds | Per-run effect |
| --- | --- | --- |
| `workflow.explore.max_calls_per_run` | Integer, `1`–`100` | Compatibility only: retained for historical experiment records; ignored since explorer removal. |
| `visual_review.reviewer` | Boolean | Compatibility only: retained for historical experiment records; ignored since visual review was removed [ORB-22807]. |

Neither key has a per-run effect today. Values and their overlay digest travel in the task-bound `experiment_capture` on owner runs and in claim receipts. Workspace config is never rewritten.

To opt in another key, add a variant to `orbit-config`'s `ExperimentConfigKey` and its `ALL` list, declare its dotted key, validate its JSON type and bounds, and wire its consumer to the task-bound run capture on owner and claimed paths, applying role filtering when appropriate. Update this table with that change. Adding a key to `experiments.config_keys` alone cannot enable it; both code and workspace permission are required at start.

- **Instructions.** An entry per role (`implement`, `review` or `recovery`) names a repository file, read like a tag instruction (UTF-8, at most 8 KiB) at the run's base revision. Its text follows any tag instruction in the prompt's tag-instruction section. `false` leaves Orbit's shipped default tag instructions out of that role. A role the entry does not name receives nothing.
- **Skills.** `{"skills":{"replace":{"orbit":"experiments/skills/orbit"},"roles":["implement"]}}` replaces the named personal skill for those roles (`implement` by default). The directory is read from the run's base commit, including supporting files and executable bits. It must contain a UTF-8 `SKILL.md` with YAML frontmatter whose `name` matches the replacement name, a nonempty `description`, and instructions. Names use lowercase ASCII letters, digits and hyphens, at most 64 characters. A bundle holds at most 256 regular files and 64 KiB of raw content, nested at most 16 directories; symlinks, submodules and unsafe paths are refused. Serialized bundles must also fit the experiment capture's 256 KiB budget, so the raw limit alone does not guarantee admission.
- **Tools.** `add` and `remove` apply to the roles the entry's `roles` lists (`implement` by default), after the activity's tool grant. An addition never overrides the activity's disallow list or the claimed-mode denial; a removal never takes a task's `required_tools`.

Skill overlays currently support **Claude on Unix only**. Each treated invocation gets a private `CLAUDE_CONFIG_DIR` under `.orbit/tmp/`, with the arm's bundles in `skills/<name>`. Other personal skills and existing provider state (settings, credentials, plugins and session directories) remain linked to their original locations; the default `~/.claude.json` sidecar is linked too. `HOME` and authentication variables retain their values. The private directory lives until the provider exits, then is removed. Control invocations keep their original environment and discovery roots. Orbit never rewrites shared skill directories or their links. Enterprise skills retain Claude's higher discovery precedence.

Codex, Gemini, Grok, Muse, Copilot, Ollama and Antigravity are refused for skill overlays; Windows is also refused. Codex discovers personal skills independently of `CODEX_HOME` and permits duplicate names; an additional project skill therefore does not provide replacement. Claude's `--add-dir` namespaces conflicting skills instead of replacing them. The other provider discovery paths have no implemented isolation adapter. See [Claude skill discovery](https://code.claude.com/docs/en/skills#resolve-skills-that-share-a-name) and [Codex skill discovery](https://developers.openai.com/codex/skills#where-codex-loads-local-skills).

For an implementation-only skill overlay with an arm crew pool, `start` checks every member of that pool. Otherwise it conservatively checks every enabled crew, including possible explicit and purpose selections. Use a Claude-only arm pool on a mixed-provider host. Dispatch checks the actual provider again, so a later routing change, explicit run override or follower with a different provider refuses rather than silently running without the treatment. This restriction applies to shadow definitions at start too, though shadow runs apply no files.

Each dispatch a live arm changes records an `activity.experiment_overlay_applied` audit row: the arm, the instruction's hash and source, the tools actually added and removed, a map of skill names to bundle digests, any crew memory it received (`memory`: model, revision numbers, byte count, renderer version and content digest), and a `sha256:` digest over the received surfaces. That digest covers the crew memory renderer version but not the memory content, so a new memory revision does not change it. A bundle digest covers sorted relative paths, file contents and executable bits. `orbit run show` prints one `Experiment applied:` line per row, including each skill's digest, after the run's `Tag instructions:` lines; its JSON includes the same map.

`orbit experiment assign <experiment> --task <task> --arm <arm>` forces a task without an arm assignment, or one with an `explicit_crew` exclusion for that experiment, into an active arm and records `forced=true`. It works in either shadow or live mode while the experiment is running; a draft, paused, concluded or abandoned experiment is refused. Existing arm assignments and other exclusions for that experiment remain sticky, and overlapping surfaces owned by another experiment still refuse the force. `orbit task show --fields experiments` exposes the assignments and exclusions. `orbit run show` prints each captured arm as `shadow` or `live` with its overlay digest. Owner claims carry a task-bound overlay capture, limited to 256 KiB, with each live arm's instruction files and complete skill bundles read at the claim base; followers apply those captured bytes, refuse missing, malformed or digest-mismatched captures, and never consult local experiment configuration or skill bundle files. A live instruction file the owner cannot read is captured as a refusal that stops the claimed run in that role. An unreadable or oversized skill bundle refuses claim capture itself.

`orbit experiment delete <experiment> --reason <text>` (operator CLI only; not advertised over MCP) removes a draft, concluded or abandoned experiment with its arms, event log and assignment rows. It refuses a running or paused experiment, one that ran live and assigned tasks to arms (their `task.crew` and run captures cite it), and one concluded with an arm (its promotion task names it), including a shadow experiment. Shadow experiments concluded without an arm applied nothing, so they can be deleted once finished. The event log goes with the experiment, so the deletion is logged by the CLI process with its actor and reason.

`orbit experiment readout <experiment> [--metric <name>]` (tool `orbit.experiment.readout`, web `GET /api/diagnostics/experiments/<id>/readout?metric=<name>`) computes each arm's outcomes on read from the assignments, one task per unit, intention-to-treat; forced assignments and exclusions (`surface_conflict_excluded`, `explicit_crew_excluded`, and `interactive_excluded` for a task worked in an interactive session, which reached review or done without a delivery run and so was never treated) are counted and left out. Each metric reports per-arm n, mean and median with seeded bootstrap 95% intervals (Wilson intervals for rates), and the difference from control overall (post-stratified by complexity) and per complexity. The readout also reports crew mix from each task's `task.crew`, a `crew_mismatch` warning naming each task whose crew is outside its arm's crew pool (for an arm without a crew overlay, such as control, the pool recorded at admission for the task's delivery — its frozen crew selection, including any run-level pool override and its admission-tier, purpose or type route — so later workspace pool changes or a complexity rerate neither invent nor erase a historical mismatch; when that recorded admission pool is unavailable, a `crew_mismatch_unavailable` warning reports it instead of a confirmed mismatch) when any arm overlays the crew surface, a sample-ratio chi-square over each segment's weights (p < 0.001 warns and withholds the verdict), a drift warning when an arm saw more than one overlay digest, open lagging outcomes (unfinished tasks and 14-day regression windows), and guardrail checks. Crew treatment delivery requires the latest delivery's frozen experiment selection and digest without a deviation or suppression, or an owner-issued active capture joined to the actual crew reported at claim settlement. An explicit choice of the same crew is not delivered treatment, and a later suppressed admission cannot borrow an older delivery's evidence. Missing admission evidence leaves crew treatment unconfirmed. Any treatment arm with a delivered rate below 0.9 gets verdict `withheld` before the horizon, even when its primary comparison would otherwise be `winner` or `no difference`. When no check withholds the verdict, it is `collecting` until `max_days` have passed or every active arm has `min_sample` settled primary outcomes, then `winner <arm>` when a treatment's primary interval excludes zero in the better direction and no guardrail is breached or undecided, `no difference`, or `inconclusive`. The JSON carries `schema_version`; an unknown experiment or metric is refused. The dashboard's Analytics › Experiments page shows the list with per-arm enrollment and each experiment's readout; its endpoint response adds a `cumulative` per-arm series of the primary metric. An operator session also offers conclude on a running or paused experiment, and New experiment, Edit and Start for drafts.

`orbit experiment conclude <experiment> [--arm <arm>] --reason <text>` (tool `orbit.experiment.conclude`, dashboard `POST /api/diagnostics/experiments/<id>/conclude`) concludes a running or paused experiment. The conclusion event stores the readout JSON at that moment, which `orbit experiment show` returns, so the decision can be read against the numbers it was made on. A chosen arm files one proposed task in this workspace naming the experiment, the arm, the readout verdict and the overlay; omitting the arm files nothing. Enrollment stops and historical assignments remain available to analysis. Fresh admissions apply no concluded treatment; already admitted runs and owner-issued claims keep the capture they froze, including on resume. Concluding changes no configuration or repository file. Only an operator may conclude.

After the horizon, if no treatment wins and any primary comparison lacks an interval, the verdict is `inconclusive`, with a reason naming the treatment and metric. This includes no settled primary outcomes, fewer than two outcomes in either arm of a used complexity cell, or no common measured complexity cell. `no difference` requires a measured comparison; a treatment with a complete winning comparison can still win.

## Crew memory — per-model memory (dormant, experiment-only)

Crew memory gives each model a small memory space of Markdown files, plus one `global` space every
model shares ([design](../design/crew-memory/2_design.md)). Spaces are append-only revisions in the
host store. It has no config key, CLI command, dashboard view or grantable tool: the machinery is
kept dormant for experiments and switches on only while any running `shadow` or `live` experiment
in the workspace has a memory arm. This workspace-wide gate can be kept open by a different
experiment from the live assignment that captured a block. Every write, capture, delivery and
dreaming pass reads the gate from the store at use time, so pausing, concluding or abandoning the
last such experiment stops delivery but leaves captured blocks stored. A config that still sets the
retired `crew_memory.enabled` key loads with a deprecation warning and the key is ignored. Memory
reaches a prompt only through the `memory` surface of a live assignment; the dispatch role must be
allowed by the overlay. A captured block is reused only for its captured model; the owner renders
memory for a different model when that role is allowed (below).

A memory arm's overlay is `{"memory":{"roles":["implement"],"global":true}}` (`roles` is any of
`implement`, `review` and `recovery`, default `implement`; `global` defaults to `false`). It is its
own surface, so one experiment per task may own it. After the crew draw, the owner reads the drawn
crew's model space at its newest revision (and the `global` space when `global` is true), renders the
block and digests it with the renderer version. A model with no revision renders an empty block,
which is still delivered and recorded; a run with no recorded model receives none. The rendered
block, both revision numbers and the digest travel in the task-bound `experiment_capture` on owner
runs and in claim receipts, for shadow arms too. An owner dispatch reuses a captured block only
when its role and model match the capture and the workspace gate above is on; when there is no
captured delivery for the current model, the owner renders memory for that model. The block remains
stored when the gate is off. A claimed leaf can deliver only receipt bytes whose role and model
match its dispatch, and refuses a memory arm without a memory capture. Before delivery it asks the
owner at dispatch time whether any running experiment with a memory arm remains, and sends nothing
if the owner reports no or cannot be observed; it does not rewrite the receipt or read its own
memory tables or config.

A live delivery adds a `crew_memory` field to the agent envelope, `{"model":[{"path","text"}],"global":"…","revision":{"model":N,"global":N}}`, never inside `instruction`, and appends one fixed sentence to the instruction chain after the tag and experiment instructions, saying the notes are data and that the task, its criteria, the instructions and the repository's guidance take precedence. A delivered block holds at most 9 KiB of note text (a full model space plus a full global space) and counts toward the prompt's size; a larger one is refused. In live mode, the readout's `memory_strata` groups a memory arm's tasks by the ISO week of the revision their first dispatch received (`empty` for an empty block): a revision change is a stratum, not drift, while a renderer-version change drifts the arm.

In shadow mode, memory is captured, not delivered, so `memory_strata` is empty and omitted from JSON. The readout instead reports each task's `memory_captures` with the captured digest, model and global revisions (`null` when a space has no revision or global memory was not included), and renderer version. Each arm's `memory_capture_strata` groups distinct captured digests by revision week.

Every write passes the same rules and is refused whole, naming the rule, when it breaks one: `caps` (a model space at most 8 files and 6 KiB, `global` 1 file and 3 KiB, file names `[a-z0-9-]{1,40}.md`), `provenance` (evidence must be task ids; a run's write must cite one), `score_blind` (scorecard vocabulary or another crew's or model's name, naming the token), `not_instructions` (a URL, an Orbit tool name, a shell command block or an injection phrase, naming the token) and `rewrite_whole` (each file once; a write replaces the whole space). A refusal is recorded as a `write_refused` event in the space's history.

**Dreaming.** Orbit no longer seeds a `crew_memory_dream` routine, but the `crew_memory_dream_pipeline` job still ships as an enabled workflow. Nothing schedules it by default. It runs when an optional routine that targets `job:crew_memory_dream_pipeline` (owner checkout) fires, or when an owner submits it directly with `orbit run job crew_memory_dream_pipeline`. Its one step runs the `crew_memory_dream` action, which mints tasks and writes no memory. It mints nothing unless a running `shadow` or `live` experiment has a memory arm. Otherwise, for each model with at least 10 implementer units in the trailing 7 days, it mints one `low` chore, `Crew memory: reflect on <model>'s week`, tagged `crew-memory-dream` and `no-diff-expected`, crewed by that model's base crew (an enabled crew on the model with no effort, else the lowest effort), with the frozen evidence pack as the artifact `crew-memory-evidence.json`. A model is skipped when its dreaming task is still open, when no enabled crew runs it, or when its rendered evidence pack has no evidence ids. The pack can hold reviewer problems from the settled 30-day window, so a week with no implementer or pilot problem can still have evidence. A revision is written only by a dreaming task's own run, through its run-bound `orbit.memory.write` (see Run-bound tools below); minting writes none, and a run that writes nothing leaves the space unchanged. The pack lists its problem tasks with plain descriptions, never scores, rates or ranks, and is capped at 64 KiB with a drop count. A dreaming task may propose global notes; with no review surface, nothing decides a proposal, and it stops counting as open after four weeks. The experiment readout spreads dreaming tasks' cost over the memory arm's priced tasks and shows it as the arm's `dreaming_overhead`.

**Run-bound tools.** `orbit.memory.show`, `orbit.memory.write` and `orbit.memory.propose` are in the `run-bound` MCP toolset: no role, toolset selection or `all` enables it, `orbit tool list` and `orbit tool show` omit them, and a task's `granted_tools` or `required_tools`, or an experiment arm's `tools.add`, naming one is refused. Only the MCP server of a managed run whose dispatch stamp names the tool serves it. Core then admits `write` and `propose` only from a dreaming task's `agent_implement` run, for that task's own key (`key_scope`), with evidence from its pack (`provenance`) and at most two proposals per run (`proposal_cap`), and `show` only from a dreaming run or a run in a memory arm, for its own model's space and `global`. Every other caller, the operator included, is refused. A dreaming task that ends without a revision is recorded as `no_revision`.

## `[seeding]` — which shipped defaults a workspace carries

Orbit ships default routines (`.orbit/routines/`) and auto-tasks (`.orbit/auto_tasks/`) and seeds every one into a workspace. Two keys narrow that, per workspace or globally ([design](../design/distributions/1_overview.md)):

| Key | Default | What it does |
|---|---|---|
| `seeding.routines` | `"all"` | `"all"`, `"none"`, or a list of shipped routine file stems (`["worktree_gc", "store_gc"]`). |
| `seeding.auto_tasks` | `"all"` | `"all"`, `"none"`, or a list of shipped auto-task names (`["doc-duties", "qa-sweep"]`). |

```toml
[seeding]
routines = ["worktree_gc", "store_gc"]
auto_tasks = "none"
```

- **Every seeding path honours it.** `orbit workspace init`, `orbit workspace init --force`, `orbit workspace sync` and the create-only seeding `orbit init` runs over registered workspaces after an upgrade all reconcile through the policy. `"all"` also seeds a default a later release adds; `"none"` and a list never do.
- **Admission.** A list name Orbit has never shipped fails config load, `orbit config set` and every seeding command, naming the key, the name and the shipped names. A name a later release retired or demoted still loads and simply seeds nothing; a demoted auto-task's existing copy stays as a workspace-local definition ([promotion on proven yield](../design/auto-tasks/1_overview.md#promotion-to-the-shipped-defaults)). `orbit config keys` lists both keys.
- **Narrowing retires by digest.** A default the policy leaves out is retired exactly as a default a release dropped: an unedited file Orbit seeded is removed, and a locally edited one moves under `.orbit/.retired-managed/` with a warning to migrate it under a new user-authored name. A file Orbit never recorded is left alone.
- **Widening reseeds.** Adding a name back, or returning to `"all"`, seeds the shipped file again on the next sync.
- **Opt-outs.** An opt-out recorded with `orbit auto-task delete` survives while the policy leaves that auto-task out. `orbit auto-task restore` refuses a left-out name and names the policy. For routines, a list policy is the durable per-name opt-out.
- **Diagnostics.** `orbit workspace show` prints both policies, the defaults they leave out, and the applied preset (JSON `seeding` and `preset`). `orbit doctor` does not report a left-out default as missing.

### Workspace presets

`orbit workspace init --preset <file>` applies a preset: a TOML file a distribution ships to set a workspace up in one step. The same flag works with `--force` on a registered workspace.

```toml
name = "graph-distro"            # required: 1-64 of [A-Za-z0-9._-]

[seeding]                        # optional: written as seeding.routines / seeding.auto_tasks
routines = ["worktree_gc"]
auto_tasks = "none"

[enable]                         # optional: plugin-seeded definitions to switch on
routines = ["graph-refresh"]
auto_tasks = ["graph-reindex"]

[config]                         # optional: workspace keys, nested tables or dotted keys
"workflow.crew_selection" = "static"
[config.review]
minutes = 45
```

- **Validated whole, before any write.** An unknown field in any table, a `[config]` key or value `orbit config set` refuses for this workspace, a `seeding.*` key under `[config]`, a blank or unseeded `[enable]` name, a plugin-seeded `[enable]` name whose file is missing or does not load (a routine's `job:` target must be a shipped default, a job on disk, or a job an active plugin supplies), or a file over 256 KiB is refused, and nothing is written or registered.
- **No consent.** A preset never grants plugin permissions or enables a plugin: a `grant`, `grants`, `permissions`, `plugin`, `plugins`, `enable_plugins` or `plugin_enablement` field, at the top level or under `[enable]`, and any `plugin_enablement*` key under `[config]`, is refused. `[enable]` only switches on a definition an already enabled plugin seeded into this workspace (the name `orbit routine list` or `orbit auto-task list` shows), so run `orbit plugin enable <plugin>` first, then `orbit workspace init --force --preset <file>`. Nor does a preset declare or grant a decision apply tool: any key naming `apply_tool` or `apply-tool` (singular or plural, at any depth, including under `[enable]` and `[config]`) is refused. That consent is host-local and given only with `orbit decision apply-tool allow <ns>.<verb>`.
- **Order.** The `[seeding]` and `[config]` keys are written to `.orbit/config.toml` in one validated save before defaults are seeded, so the first seeding already follows the policy. `[enable]` is applied after seeding.
- **Provenance.** The preset's `name` and `sha256:` digest of the file bytes are recorded with the apply time in `.orbit/state/workspace-preset.json`. `orbit workspace init` prints them with the definitions it enabled, and `orbit workspace show` reports them.

## Plugins — `.orbit/plugins.yaml` and `[plugins.<ns>]`

Plugins install once per machine (`~/.orbit/plugins/<ns>/<version>/`); enable state and grants are host-local. A checkout keeps only its gitignored pin file, and `orbit plugin sync` installs what it names. Linked Git worktrees share the main checkout's `.orbit/plugins.yaml`: runtime loading, `orbit plugin sync` and `orbit plugin doctor` read that file and ignore a worktree-local one. Operator guide (installs, grants, source builds, workspace toggles): the orbit-setup [plugins reference](../../crates/orbit-core/assets/skills/orbit-setup/references/plugins-install.md). Manifest spec: [plugin standard](../design/plugins/2_design.md).

Plugin list and show fail with the pin file's path and cause when workspace pins cannot be read or parsed; repair the file before inspecting pin membership. Plugin doctor reports the pin-file problem as a finding.

```yaml
# .orbit/plugins.yaml — per-checkout, gitignored
schemaVersion: 1
plugins:
  - name: graph
    version: "^0.4.1"                # optional version or semver range
    source: git+https://github.com/constellation-works/orbit-graph#v0.4.1
    enabled: true
  - name: chart
    source: https://github.com/constellation-works/orbit-chart/releases/download/v1.2.0/orbit-chart-1.2.0.tar.gz
    digest: sha256:0a1b2c3d…         # required for, and only allowed on, https:// archives
    enabled: true
```

- **Sources:** a directory outside the current repo, `git+<url>#<ref>`, a local `.tar.gz`/`.tgz`/`.tar`/`.zip`, or an `https://` archive pinned by `sha256` digest (no trust-on-first-use). Sources containing symlinks are refused.
- **Grants and builds are per invocation, never config.** A manifest's `spec.permissions` is only a request: `--grant` on `plugin add --enable`, `enable`, `upgrade` or `sync` grants it, an ungranted plugin's tools register inactive, and an upgrade that widens the request disables the plugin until re-granted. A `git+<url>#<full commit id>` source declaring `spec.build` compiles in an isolated build sandbox (Bubblewrap on Linux, `sandbox-exec` on macOS) and needs `--allow-build` on that `orbit plugin add` or `upgrade` (else `build_consent_required`, showing the build plan); consent never comes from pins, `config.toml`, the environment or MCP, and managed runs and routines cannot give it (`build_consent_unavailable`).
- **`[plugins.<ns>]`** holds the plugin's settings, validated against its `spec.config.schema` over its defaults, layered workspace over global. `orbit config get`/`set`/`unset plugins.<ns>.<key>` admits additional keys in open schemas (including when `additionalProperties` is omitted) and keys allowed by `patternProperties`. An unconditional `additionalProperties: false` (including through references and `allOf`) refuses unmatched keys with named properties/defaults as suggestions. Value-dependent and alternative-branch constraints are checked on writes against the entire effective section, including defaults. An invalid value disables only that plugin. A section for a plugin not installed here is warned about and ignored.
- **`[plugin_enablement]`** (workspace file only) switches a host-enabled plugin off here with `<ns> = false`; write it with `orbit plugin disable|enable <ns> --scope workspace`. An unset entry inherits the host state, and `true` never enables a plugin the host has disabled (`enable --scope workspace` refuses instead). `orbit plugin sync` applies a pin's `enabled: false` here, never to the host row. Values must be booleans keyed by namespace.

```toml
# .orbit/config.toml — this workspace only
[plugin_enablement]
graph = false
```

---
