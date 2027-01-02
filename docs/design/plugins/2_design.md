---
title: Plugins — Design
owner: claude
created_date: 2026-09-20
updated_date: 2026-12-29
last_validated: 2026-12-29
status: Accepted
feature: plugins
doc_role: design
type: design
summary: "Design: implemented plugin manifest, lifecycle, grants, brokered agent calls, consented builds and declarative extensions."
tags: [plugins, tools, routines, auto-tasks, dashboard, cli]
---

# Plugins — Design

This doc holds the specification and contracts behind [1_overview.md](./1_overview.md), which states the problem and the goal.

## 1. Contribution model

| Contribution | Manifest key | Where it lands | Surfaces derived |
|---|---|---|---|
| Tools | `spec.tools[]` | `ToolRegistry` as `<ns>.<verb>`; MCP as `<ns>_<verb>` | tool host, MCP `tools/list`, `orbit tool run`, `orbit <ns> <verb>`, panel source |
| CLI group | derived from tools (`cli:` override) | `orbit <ns> …` | clap subcommand built from the input schema |
| Activities / jobs | `spec.definitions.activities`, `.jobs` | catalog layer `plugin:<ns>` (§4.5) | `job:<name>` routine targets, `orbit run job` |
| Routines | `spec.definitions.routines` | seeded to `.orbit/routines/<ns>-<name>.yaml`, `enabled: false` | clock tick |
| Auto-tasks | `spec.definitions.auto_tasks` | seeded to `.orbit/auto_tasks/<ns>-<name>.yaml`, `enabled: false` | clock tick, `orbit auto-task` |
| Skills | `spec.skills[]` | linked into `skill_link_roots` as `<ns>-<directory-name>` | Claude/Codex skill discovery |
| Config | `spec.config` | `[plugins.<ns>]` in `config.toml`, validated by the plugin's JSON Schema | `orbit config`, Config tab provenance |
| Dashboard | `spec.web.panels[]`, `.links[]` | generic panel renderer; link tiles | `/api/plugins/<ns>/…`, one `plugins` tab group |
| Pages | `spec.web.pages[]` | a bundle digest recorded at install; served and drawn by the [plugin pages](../plugin-pages/2_design.md) builds | `pages[]` in `orbit plugin show` and `GET /api/plugins`; sub-tabs under Plugins |

The **namespace** `<ns>` is `metadata.name`. It owns tool names `<ns>.*`, the CLI group
`orbit <ns>`, config `[plugins.<ns>]`, the provenance tag `plugin:<ns>` on seeded definitions
and minted tasks, and the catalog layer. Every built-in `Commands` variant is reserved; a
collision fails the load of that plugin only.

Skill IDs are namespaced too (`skills/graph` in `acme` links as `acme-graph`), reported by
`orbit plugin validate`. Linking may repair an older target from the same plugin but never
replaces a link owned by shipped skills, another plugin, or the user.

**`orbit.<ns>.*` is reserved for Orbit-originated plugins.** A manifest with
`metadata.publisher: constellation-works` and `metadata.origin: orbit` claims tool names
`orbit.<ns>.<verb>` (MCP `orbit_<ns>_<verb>`) and keeps `orbit <ns>` as its CLI group; every
other publisher gets bare `<ns>.*`. `origin: orbit` is honoured only when Orbit fetched the
source from a `git+` URL under `github.com/constellation-works`, or its manifest digest is in
the bundled first-party list; a local directory's Git remotes are never evidence. Any other
claim is refused at load. `orbit plugin migrate` emits no `publisher`/`origin`, so migrated
orbit-graph sidecars register bare `graph.*` until the author adds both fields and installs
from the verified `git+` source (or a release bundles the digest).

## 2. Manifest

A plugin source keeps its plugin in a dedicated `.orbit-plugin/` directory. That directory is
the **plugin root**: it holds the manifest, still named `plugin.yaml`, and every file the
manifest names. Product code beside it is never installed.

```
<repo>/
  .orbit-plugin/            ← plugin root
    plugin.yaml             ← manifest
    bin/                    ← backend launcher (backend.command)
    schemas/
    skills/
    definitions/            ← activities, jobs, routines, auto_tasks
    tests/conformance/
  src/ crates/ docs/ …      ← product code, never installed
```

```yaml
# .orbit-plugin/plugin.yaml — at the plugin root
schemaVersion: 2
kind: Plugin
metadata:
  name: graph                     # namespace: graph.recommend, `orbit graph recommend`, [plugins.graph]
  version: 0.4.1
  description: Leakage-safe file/symbol recommendations from verified change history.
  publisher: constellation-works
  homepage: https://github.com/constellation-works/orbit-graph
spec:
  requires:
    orbit: ">=0.24.0 <1.0.0"        # semver range on the host binary
    host_api: 1                     # protocol major (§4.8)
    platforms: [linux, macos]
    programs: [git]                 # host programs the backend spawns; resolved at enable (§4.3)

  backend:
    type: exec                      # exec | mcp
    command: bin/orbit-graph        # relative to plugin root, or absolute
    args: [orbit-tool]              # exec: tool name arrives in the request envelope
    timeout_ms: 30000
    sandbox: default                # default | none  ('none' needs the `unsandboxed` grant)

  permissions:                      # REQUESTED. Granted by the operator at `orbit plugin enable`.
    fs:
      read:  ["{{workspace}}"]
      write: ["{{workspace}}/.orbit-graph", "{{plugin_state}}"]
    network: none                   # none | loopback | any
    env_pass: []                    # names copied from the parent env (never values)
    orbit_tools: [orbit.task.show, orbit.search]   # callbacks the backend may make

  tools:
    - name: recommend               # canonical graph.recommend, MCP graph_recommend
      description: Recommend files or symbols for a task or free-text query.
      execution_kind: read_only     # read_only | mutating
      mcp_scope: workspace          # workspace | global | none
      input_schema:  { $ref: schemas/recommend.request.json }
      output_schema: { $ref: schemas/recommend.response.json }
      cli: { verb: recommend, positional: [query] }   # optional override of the derived clap shape
    - name: status
      execution_kind: read_only
      mcp_scope: workspace
      input_schema: { type: object, properties: { repository: { type: string } } }
    - name: maintain
      execution_kind: mutating
      mcp_scope: workspace
      input_schema: { $ref: schemas/maintain.request.json }

  definitions:
    activities: [definitions/activities/*.yaml]     # schemaVersion 2, kind: Activity (agent_loop or plugin.tool_call)
    jobs:       [definitions/jobs/*.yaml]
    routines:   [definitions/routines/*.yaml]       # seeded enabled:false
    auto_tasks: [definitions/auto_tasks/*.yaml]     # seeded enabled:false

  skills: [skills/graph]                            # dirs containing SKILL.md

  config:
    schema: schemas/config.json                     # validates [plugins.graph]
    defaults: { index_dir: ".orbit-graph" }

  web:
    panels:
      - id: status
        title: Graph index
        source: tool:status                          # read_only tools only
        render: kv                                   # kv | table | markdown | json
        group: diagnostics                           # diagnostics | operations | config
        refresh_ms: 30000                            # optional; 1000..3600000
    links:
      - title: Graph explorer
        url: "http://127.0.0.1:{{config.explorer_port}}"
    pages:                                           # sub-tabs under Plugins (plugin pages design)
      - id: overview
        title: Graph
        root: web/overview                           # holds index.html, the markup
        scripts: [app.js]                            # .js or .mjs, written in this order
        styles: [app.css]                            # .css, written in this order
        kit: 1                                       # optional bridge version
        tools: [status]                              # this plugin's read_only tools only
        actions: [maintain]                          # optional; its mutating tools, each run confirmed by the operator

  tests: [tests/conformance/*.yaml]                  # request/response goldens run by `orbit plugin test`

  secrets:                                           # names only; values are set by the operator (§3)
    - name: refresh_token
      description: OAuth refresh token for the graph service.
      rotatable: true                                # the backend may replace it (`secret_updates`)
```

Rules:

- `deny_unknown_fields` everywhere; `$ref` resolves only inside the plugin root.
- Templates are limited to `{{workspace}}`, `{{plugin_root}}`, `{{plugin_state}}` and
  `{{config.<key>}}`. Filesystem templates render against the effective `[plugins.<ns>]`
  values (workspace config over global config over manifest defaults), stringifying non-string
  scalars. Conformance instead uses manifest defaults plus explicit fixture overrides (§5),
  excluding caller settings. A workspace root, plugin root or plugin state folder is refused
  when its path is not valid UTF-8 or contains `*` or `?`: filesystem rules are text and read
  those two characters as wildcards.
- Every path is canonicalised and must stay inside the plugin root or the granted fs profile.
  A rendered relative fs root is relative to the plugin root everywhere (validation,
  registration, conformance, call-time sandboxing), never to Orbit's working directory.

## 3. Lifecycle and state

```
orbit plugin add <path|git+url#ref|archive>   →  installed   (~/.orbit/plugins/<ns>/<version>/)
orbit plugin add <git+url#commit> --allow-build
                                              →  installed   (spec.build ran in the build sandbox; build recorded)
orbit plugin upgrade <ns> <source> [--grant …] [--allow-build]
                                              →  upgraded    (permission diff printed; widening requires re-consent)
orbit plugin enable <ns> [--grant fs,network,orbit_tools,unsandboxed,agent_tools] [--follow <program>] [--workspace]
                                              →  active      (tools Active; definitions seeded; skills linked)
orbit plugin disable <ns>                     →  installed   (tools Inactive; seeded definitions skipped with a warning)
orbit plugin enable|disable <ns> --scope workspace
                                              →  this workspace's toggle only (host row untouched)
orbit plugin remove <ns> --yes                →  gone        (prints retained ~/.orbit/state/plugins/<ns> path)
orbit plugin remove <ns> --yes --purge-state  →  gone        (also deletes this plugin's Orbit-owned state)
orbit plugin remove <ns> --yes --record-only  →  gone        (record only; every installed file and secret is left in place)
orbit plugin secret set <ns> <name>           →  secret set  (value from stdin or a no-echo prompt, never argv)
orbit plugin secret list <ns> | rm <ns> <name>
orbit plugin list | show <ns> | doctor | validate <dir> | test <dir> | scaffold <ns> | sync | migrate
```

**Plugin sources.** `add`, `upgrade`, `sync`, `validate <dir>` and `test <dir>` resolve a
source to its plugin root before reading anything:

- A directory or `git+` checkout resolves to `<source>/.orbit-plugin/`, which must be a real
  directory (not a link) holding `plugin.yaml`. A path that is itself a `.orbit-plugin`
  directory is taken as the plugin root.
- An archive holds `.orbit-plugin/` at its top or inside one wrapper directory, as
  `git archive` and release tarballs produce.
- A source whose only manifest is a top-level `plugin.yaml` is refused; the error names the
  expected `.orbit-plugin/plugin.yaml` path. There is no fallback.
- Only the plugin root is walked, checked and copied: the symbolic-link refusal and the
  confinement roots apply to `.orbit-plugin/`, so a link elsewhere in the repository does not
  block an install. An archive is still refused whole if any member is a link, because its
  members are unpacked before the plugin root is known.
- `~/.orbit/plugins/<ns>/<version>/` holds the plugin root's contents, with `plugin.yaml` at
  its top; `{{plugin_root}}` and `ORBIT_PLUGIN_ROOT` point there. That is an internal layout,
  not a source form. Manifest paths stay relative to the plugin root, so moving an unchanged
  manifest into `.orbit-plugin/` keeps its bytes and its `manifest_digest`.

`validate` and `test` report the resolved plugin root. `scaffold <ns>` creates
`<ns>/.orbit-plugin/`, and `migrate --out-dir <dir>` writes into `<dir>/.orbit-plugin/`.

**Only a consented, commit-pinned `git+` source runs plugin code at install.** Every other
form must already contain its backend executable, including any `spec.build` output it
declares. A `git+<url>#<full commit id>` source whose manifest declares `spec.build` builds
in a deny-by-default sandbox only with `--allow-build` on that `add` or `upgrade` command line;
`sync` and a pin alone never build. The contract — build sandbox, network phases, consent,
artifact digest, build record and doctor rows — is
[specs/install-time-build.md](./specs/install-time-build.md).

**Workspace toggles.** The host row is the ceiling; a workspace may narrow it.
`--scope workspace` writes `[plugin_enablement] <ns> = true|false` into the selected
workspace's `config.toml` and nothing else. The effective state in a workspace is the host
state AND the toggle, and an unset toggle inherits (on).
The staged workspace file is validated with the host config underneath it before the toggle
is saved. A workspace crew pool may name a host-defined crew; a crew absent from both files
still prevents the write.

- A workspace disable takes the plugin's whole surface off in that workspace only: tools
  (listed and `orbit <ns>` calls refuse with `plugin_disabled_in_workspace`), job and activity
  catalog layers, seeded routines and auto-tasks (skipped with a warning naming the workspace),
  config contracts stay published, dashboard panels. Other workspaces keep it.
- A workspace enable while the host row is disabled is refused with `plugin_disabled_on_host`
  and writes nothing: a toggle can never switch on what the host has not consented to.
- The toggle is outside the grants witness. It can only narrow, so a tampered toggle can take
  a plugin off but never widen its grants or switch on a host-disabled plugin.
- `[plugin_enablement]` in the global `config.toml` is refused at load with a typed
  `host_configuration` error naming the host and file (not the caller's `invalid_input`);
  host enablement is the plugin store row. Final recovery treats that error as transient
  infrastructure, and `orbit doctor` reports the misplaced table with its exact fix. A workspace file holding only the toggle table does not count as a
  workspace config layer, so the replace-only execution keys keep inheriting from global.
- Skill links are host-level and stay while the host row is enabled.
- `list`, `show` and `doctor` report the host state beside the effective one and why it
  differs; `doctor` treats a workspace toggle as a choice, not a finding.
- Long-lived hosts (MCP server, dashboard) compare the toggles a cached runtime was built
  from with the file on disk, so a toggle write shows on the next call without a restart.

**Skill links.** Enable creates only the namespaced links `plugin validate` reports, in
discovery roots that are siblings of the active global root (`~/.orbit` →
`~/.agents/skills`, `~/.claude/skills`; `--root /path/to/root` → `/path/to/.agents/skills`,
`/path/to/.claude/skills`). Disable removes only links whose targets are inside the global
root's `plugins/<ns>/`. An enabled install or upgrade removes links into older
version directories before linking the current manifest's skills, including when
the manifest drops or renames a skill. Links into the current install and links
outside the namespace are preserved. `plugin doctor` reports dangling skill links
into any version directory in the namespace, including versions already pruned.

**One version directory per namespace, swapped whole.** The `plugins` row's `install_path` is
the only authority for where a plugin lives: the loader reads it, every lifecycle verb verifies
it, and the sandbox profile is built from it. There is no `current` link; `add` prunes one left
by an older Orbit.

- `add` copies the plugin root into a staging directory inside `~/.orbit/plugins/<ns>/` and
  publishes it with a single `rename`, so a concurrent reader (clock tick, MCP server,
  dashboard) never loads a half-written tree. Replacing a tree renames the old one aside
  first; in that window a reader gets "not installed", not half a plugin.
- The swap rolls back if anything fails before the row is written, including failure to
  rename the staged tree after displacing an existing install. The stored row is unchanged.
  If the previous tree cannot be restored because the live path is occupied or an I/O
  operation fails, Orbit keeps the displaced bytes under `.replaced-*` and reports that
  recovery path; it does not delete the displaced tree or a competing occupant
  of the live path.
- Once the row names the new tree, everything else under `~/.orbit/plugins/<ns>/` (the
  replaced version, a stale `current`, crash scratch) is pruned: old trees are readable to
  every backend (§4.3). `remove` deletes the whole namespace directory after the same
  install-path check; `--record-only` leaves every file.
- `add`, `upgrade` and `remove` of one namespace are serialized by a per-namespace lock file
  beside its grant witness (`plugins/.grants/<ns>.lock`), held from reading the row until the
  tree, row and witness all agree. A second operation waits, then reads the row the first one
  left, so it never prunes another install's tree or staging, and an `upgrade` whose plugin was
  removed meanwhile refuses instead of installing afresh. Source resolution and fetching run
  before the lock, and different namespaces never wait on each other.

**Plugin state.** By default, `remove` leaves `{{plugin_state}}` under
`<global_root>/state/plugins/<ns>/` and prints its path. `--purge-state` deletes only
that namespace's state tree after verifying the install path and refusing symlinks in
the state path; it cannot be combined with `--record-only`. Data the plugin wrote
outside `{{plugin_state}}` (such as `.orbit-graph/`) is retained in either mode.

**Plugin secrets.** A plugin that calls an authenticated service declares the credentials it
needs in `spec.secrets` (`name`, `description`, `rotatable`) instead of keeping them in
`{{plugin_state}}`. Only names live in the manifest. A name starts with a lowercase letter, then
uses lowercase letters, digits, `_` or `-` (at most 64 characters); it is declared once and
namespaced to the plugin. The
operator supplies values; a value never enters argv, the environment, logs, audit rows,
`plugin show`, `/api/plugins`, the dashboard or an MCP response.

- **CLI (operator only).** `orbit plugin secret set <ns> <name>` reads the value from stdin or,
  on a terminal, a prompt with echo off; one trailing newline is dropped. Anything after the
  name is refused without being echoed, and a name the installed manifest does not declare is
  refused. `list <ns>` prints each declared name as `set`/`unset` with its last-updated time,
  plus any stored name the manifest no longer declares (`undeclared`); `rm <ns> <name>` deletes
  one. No `secret` verb is a callback entry point, so a plugin backend running any of them is
  refused `policy_denied` before stdin or the store is touched (§4.3).
- **Storage.** On Unix, one JSON file per plugin at
  `<global_root>/state/plugin-secrets/<ns>.json` has mode `0600` in a `0700` directory; it is
  replaced by rename and written under a per-plugin lock file. Each
  write stamps a fresh random `version`; the store offers a versioned get for per-call delivery
  and a compare-and-swap put (applied only against the expected version, or only when unset)
  for backend rotation. There is no OS keychain backend: one file
  format keeps the semantics identical on every host and lets compare-and-swap sit under a
  single lock. The global root must already be provisioned before a mutation; each write syncs
  the directory chain through that root so concurrent initialization cannot leave an acknowledged
  secret unreachable after a crash. Ancestors above the global root are not opened. On Windows,
  Orbit cannot yet restrict the file to its owner, so `set` and backend rotation are refused
  before any directory or file is created. So is a deletion that leaves other values, because it
  saves them again; the file stays as it was. `list`, deleting the last value and
  `plugin remove` still work.
- **Unreadable to plugins.** `state/plugin-secrets/` is on the plugin sandbox's unreadable list
  with nothing granted back, not even a plugin's own file (§4.3); the host reads a value and
  hands it over. Agent sandboxes cannot read or write it either: every sandboxed agent run
  masks `state/plugins/` and `state/plugin-secrets/`, and an agent's plugin calls reach the
  backend through the run's host-side broker, which reads the store on the host
  ([specs/agent-call-broker.md](./specs/agent-call-broker.md) §6). Inside the mask the store refuses
  with "not visible from an agent sandbox" rather than reading as unset, and so do
  `plugin secret`, the secret rows of `plugin doctor` and `plugin remove`.
- **Delivery.** Each backend call carries the plugin's declared secrets in the request itself:
  `context.secrets` on the `exec` stdin envelope, `params._meta.orbit.secrets` on an `mcp`
  `tools/call` (§4.2). The object maps each declared name that is set to
  `{"value": …, "version": …}`; an unset name is omitted rather than an error, and the object
  is present exactly when the manifest declares secrets. The host reads the plugin's own store
  file — keyed by the installed row's name, filtered to the manifest's declared names — once
  per call, so a value set while an `mcp` server runs reaches its next call without a respawn.
  Nothing goes into the child's environment or argv. No grant is needed, and a plugin never
  receives another plugin's secrets or a stored name its manifest no longer declares. The
  call's audit row records the delivered names (§4.4), never a value. `orbit plugin test`
  never opens the store; goldens supply fixture values instead (§5).
- **Rotation.** A backend may replace a secret it declares `rotatable: true` by answering with
  `secret_updates: {"<name>": {"value": …, "expected_version": …}}` — beside `ok`/`output` on
  the `exec` stdout, as `result._meta.orbit.secret_updates` on an `mcp` `tools/call` result.
  `expected_version` is the version the call was delivered, or `null` to write only while the
  secret is unset; it must be present. The host applies each entry with the store's
  compare-and-swap, so of two calls rotating from the same version exactly one is applied and
  the other stores nothing. An entry for an undeclared or non-`rotatable` name, a malformed
  entry, a stale `expected_version`, or a run with no store (`orbit plugin test`) is refused.
  A refusal is never fatal: it is a warning-level diagnostic naming the plugin, tool, secret
  and cause — never a value — and the call returns exactly what it would have (its output, or
  the error it reported). Updates are applied whether `ok` is `true` or `false`, and before
  `output_schema` is checked, so a token refreshed ahead of a call that then failed is kept.
  A process that answered cannot be sent a message afterwards, so a backend learns the
  outcome from the next call's `secrets`, which carries whatever the store now holds. The
  call's audit row records each name as `applied` or `refused` (§4.4). A plugin that declares
  a `rotatable` secret can change Orbit's stored state on any call, so every call of its tools
  reserves its audit record first, `read_only` ones included. An entry whose name is
  not a valid secret name is refused without being logged or audited by name.

  **Response masking.** The host replaces every known secret value delivered for that call,
  and every value the backend reports in `secret_updates` (applied or refused), with
  `[secret]` before returning backend results or errors. Overlapping matches are masked as
  one span. This covers `exec` JSON output
  and zero-exit failures as well as nonzero-exit stderr; `mcp` structured content, JSON or raw
  text, fallback content and tool/transport errors receive the same guard. Nested JSON string
  values and object keys, error code/message/detail, schema diagnostics and rotation
  diagnostics/audit names are masked without relying on credential patterns or environment
  values. Ordinary fields and nonstring types retain their meaning; a masked object key that
  collides with another key gains a numeric suffix to preserve both fields. `output_schema` checks
  the original output, and rotations apply to the original update values before masking;
  a valid response can therefore contain a masked string that no longer satisfies a schema
  constraint on that string. This is exact-value masking (including the JSON-escaped and
  JSON Pointer spellings diagnostics use), not protection against a backend deliberately encoding or splitting credentials.

  OAuth refresh with X, which invalidates the old refresh token on every refresh: the backend
  reads `refresh_token` from `context.secrets`, exchanges it for an access token and a new
  refresh token, and answers `{"ok": true, "output": {…}, "secret_updates": {"refresh_token":
  {"value": "<new>", "expected_version": "<version it was delivered>"}}}`. If another call
  refreshed first, this update is refused and the stored token is the other call's.
- **Lifecycle.** `enable` (and `add --enable`) warns once per declared secret that has no value.
  `upgrade` (and any reinstall) keeps each secret the new manifest still declares, value and
  version intact, and deletes the rest. `remove` deletes the plugin's secrets unless
  `--record-only` is passed. `doctor` reports every declared-but-unset secret.

Secrets are never shared across plugins and cannot appear in `{{config.*}}` templates or panel
links.

**Every verb that touches the recorded tree checks it first.** `enable`, `disable` and
`remove` apply the loader's install-path check (below) before seeding from, unlinking by or
deleting a tree, and on refusal leave the row intact. Recovery is `orbit plugin add` or
`orbit plugin remove <ns> --yes --record-only`.

**Workspace declares, host installs.** A committed `.orbit/plugins.yaml` pins what a workspace
uses:

```yaml
schemaVersion: 1
plugins:
  - name: graph
    version: "0.4.x"
    source: git+https://github.com/constellation-works/orbit-graph#v0.4.1   # installs its .orbit-plugin/
    enabled: true
```

- Install is global only (once per host under `~/.orbit/plugins/`, shared by every
  workspace). Plugin trees are never vendored; a `source:` inside the repository is refused.
- Git sources accept only `git+https://…`, `git+ssh://…` and SCP-style `git+git@host:path`.
  Other transports, URL-shaped options and refs beginning with `-` are refused before Git is
  spawned. Clones disable user-selected protocols and terminal prompts, permit only HTTPS and
  SSH, and end option parsing before the URL.
- A plugin root containing a symbolic link is refused before copying, naming the entry;
  `load_plugin_dir` repeats the walk so a hand-edited install cannot become active.
- `orbit plugin sync` converges this host and workspace from the pin file: installs missing
  plugins, applies `enabled: false` as this workspace's toggle (never the host row), and
  applies `enabled: true` only after permission review: a host-disabled plugin needs the
  grant-consenting host enable, and a toggle left `false` is switched back on. A committed pin is never grant consent; pass the complete
  reviewed set with `--grant`. For an already-enabled plugin, sync seeds or refreshes its
  routines and auto-tasks in the current workspace.
- Before installing a pin, sync checks that the source manifest declares the pinned namespace
  and satisfies any version requirement. A mismatch is reported unsatisfied with nothing
  written, enabled, linked or seeded; sync continues with other pins.

Grants, install paths, digests and enable state are **host-local** (SQLite `plugin_store`,
next to `tool_store`). The pin's `enabled: false` only ever writes the syncing workspace's
toggle, so syncing one workspace never changes the host row or another workspace; `enabled:
true` may enable the host row, and grants still require explicit consent. A pinned
plugin that is not installed or lacks requested grants gets its tools registered via
`register_inactive` and one deduped diagnostic naming the missing step.

**The recorded grant set is tamper-evident.** `orbit plugin enable` and an upgrading `--grant`
write an integrity value over the authorized set to `~/.orbit/plugins/.grants/<ns>.json`. The
loader refuses a row whose grants do not match it: no tools, a `doctor` finding, and a `denied`
audit row when the refusal begins (§4.4). The value is
`sha256("orbit.plugin.grants.v1\n<ns>\n<enabled|disabled>\n<sorted grants>")` — a plain
digest, not a MAC, because the child can read the whole global root. What bounds an attacker
is the write boundary: `orbit_tools` makes no Orbit store writable and never `plugins/` (the
host runs a confined backend's calls, §4.3), and an `fs` grant may write beneath the global
root only inside the plugin's `{{plugin_state}}` (§4.3) [ORB-12778].

- Grant and build witnesses use private files. The loader requires an owner-only regular file
  and host-owned, non-symlink directories beneath the global root. Reauthorization replaces
  a regular witness with owner-only permissions. When other users can write to one of
  these directories, the refusal leaves its mode alone and names the directory and the `chmod`
  that repairs it, and says to check what was written there meanwhile; both doctor commands show
  the same text.
- An enabled row with no witness is refused, even without grants. Witnesses are not back-filled
  from existing rows; re-run `orbit plugin enable <ns>` (with its required grants) to authorize
  a legacy installation. A new disabled install records a disabled, empty-grant witness.
- When a manifest's request widens without re-consent, the installer first writes a disabled,
  empty-grant witness, so the old witness cannot be replayed against the new manifest.
- The witness also records the path each `requires.programs` entry resolved to at that
  consent (§4.3), along with the original PATH link for each program the operator chose to
  follow. These paths live in the host-owned witness itself.
- The witness holds the digests of the code the grant covers: the plugin's folder and each
  program it runs from outside it ("Files digest binding" below).

**The row's install path is held to the install root.** The witness covers only `name`,
`enabled` and grants (binding version or digest would refuse every upgrade), so a backend could
repoint `install_path` at a tree it wrote, with a matching digest. Every enabled row's
`install_path` must therefore resolve physically and strictly beneath `~/.orbit/plugins/<ns>/`
before anything is read from it (else a `denied` audit row and one diagnostic), checked at load
and on every `orbit_tools` callback [ORB-12785].

**Seeding follows the managed-asset rule.** Routines, auto-tasks and skills are written once
with `provenance: plugin:<ns>@<version>` and a digest in `.orbit-managed-plugin-assets.json`,
kept separate from the shipped catalog's `.orbit-managed-assets.json` so plugin entries never
retire a shipped default. An upgrade re-seeds only files whose digest still matches the
previously shipped version; a customised file gets a warning and a `--force` path. Activities
and jobs are not copied: they form a catalog layer (§4.5).
Before seeding either schedule catalog, Orbit checks both destination directories, manifest
paths and definition paths. Symlinks in any existing destination component, including dangling
links, refuse the enable without writing schedule files or plugin provenance in either catalog;
`--force` does not bypass this confinement check.

## 4. Contracts Orbit enforces

### 4.1 Placement, never permission

The manifest declares where a tool appears (`mcp_scope`, CLI shape) and its execution
kind. Three generic governed rows in `orbit-common/src/governance/authorization/catalog/entry.rs`
set the capability floor:

| Declaration | Governed row | Caller capabilities |
|---|---|---|
| `execution_kind: read_only` | `PLUGIN_TOOL_READ_ONLY` | `Agent`, `Operator`, `Runner` |
| `execution_kind: mutating`, `agent_callable` omitted or false | `PLUGIN_TOOL_MUTATING` | `Operator`, `Runner` |
| `execution_kind: mutating`, `agent_callable: true`, with recorded `agent_tools` consent | `PLUGIN_TOOL_AGENT_CALLABLE` | `Agent`, `Operator`, `Runner` |

**Decision: per-tool declaration plus explicit consent.** A plugin author may mark an
append-only or proposal-only mutation `agent_callable: true`. The default is false, and
true is rejected on a read-only tool. The host does not prove append-only behavior; the
operator reviews the backend and grants `agent_tools` for the declared tool verbs at the
installed manifest digest. Missing consent makes the plugin inactive. This admits interactive
agent sessions over `orbit mcp serve` without `--operator`, `orbit tool run`, and the derived
CLI group. It grants no operator authority, filesystem access or callback permissions.
Activity allowlists and deny policies remain separate restrictions; `required_tools` or
allowlist membership alone never grants a capability. `ORBIT_OPERATOR` and `--operator`
keep their existing behavior. Calls retain the ordinary audit trail and caller identity.
Task filing rejects a `required_tools` entry for a mutating plugin tool that is not
declared `agent_callable`, since the implementing agent cannot acquire operator or
runner capability. Missing `agent_tools` consent leaves the plugin inactive and its
tools unavailable for filing until the operator grants consent.

`orbit plugin enable` and `add --enable` show the agent-callable mutating tool names and
whether `agent_tools` was granted. `list` names those tools, and `show` reports each declaration
beside requested versus granted permissions. Adding a declared verb on upgrade is permission
widening, even when `agent_tools` was already granted for other verbs. Removing or reordering
verbs does not widen permissions. Older hosts reject manifests using this new field or grant;
upgrade Orbit before enabling them.

An unmanaged local CLI invocation with no declared agent or operator identity
gets no capability for ordinary governed operations, including the owner's
read-only drain tools. Only plugin tool authorization resolves it to `Agent`.
This applies to both `orbit <ns> <verb>` and `orbit tool run <ns>.<verb>`:
`read_only` and consented `agent_callable` mutations succeed without `ORBIT_OPERATOR=1`;
other mutations require operator or runner capability. Session grants, an explicit
operator override, an agent envelope, and an interactive terminal keep their
precedence over this fallback. MCP callers use their session capabilities;
the local CLI fallback does not raise an unidentified MCP session.

`permissions:` is a *request*. `--grant` on an enabling add, enable, upgrade or sync is the
only source of authority, and `orbit plugin show` prints requested vs granted. A stored grant
set that fails its witness (§3) grants nothing on every surface.

**Grant list semantics.**

- An explicit `--grant` list is the complete authorized set and replaces the recorded one
  (`add --enable`, `enable`, grant-consenting `sync`). Omitting `--grant` on `enable`
  preserves recorded grants, so disable/re-enable needs no restatement.
- A narrower list revokes down to it; `--grant none` records an explicit empty set.
- `--grant all` (every grant this build knows) and `--grant requested` (exactly what
  `permissions`/`backend.sandbox`/`tools[].agent_callable` ask for) are the other reserved spellings. None of the three
  mixes with a literal list; each replaces the witness like a literal list does.
- Grants are validated identically whether fresh or read back from storage: an unrecognized
  name (retired, renamed, or from a newer Orbit) refuses the row rather than being dropped.
- `orbit plugin add --grant …` without `--enable` is rejected.

**Upgrade and widening.** On a manifest digest change, `add` and `upgrade` compare filesystem
roots, network mode, env names, Orbit-tool allowlist, sandbox mode and agent-callable tool verbs. Filesystem roots are
compared after `{{config.<key>}}` renders against global `[plugins.<ns>]` over that manifest's
`spec.config.defaults` (a workspace override is not host-wide, so it cannot hide a default
another workspace would open) and each root is physically resolved the way the sandbox opens
it. A rendered root that is unchanged, or that lies inside a root the previous manifest already
opened, is not widening; a parent, a sibling, or any other new directory is. Unchanged or
narrower keeps the enable/grant state. Any widening disables the plugin, clears its grants and
witness, prints the widened requests, and names the full `orbit plugin enable <ns> --grant …`
command.
`plugin upgrade <ns> <source>` requires an explicit, non-empty source and always prints the
diff; its own `--grant …` is explicit re-consent. Omitting the source refuses before any
fetch or install. The recorded `plugins.source` field is informational: the host-owned grant
witness does not bind that field, and a backend granted `unsandboxed` can rewrite the
database. Review and supply the intended source on every upgrade rather than copying it from
the database without checking it.

**Manifest digest binding.** Every load hashes the on-disk `plugin.yaml` and compares it to
the row's install-time `manifest_digest`. A mismatch registers the plugin inactive with a
diagnostic naming both digests; recovery is `orbit plugin add <source> --force` then
`orbit plugin enable <ns> --grant …`. The profile compiled for a call is always the granted
one. The comparison is meaningful only because `install_path` is first held to
`~/.orbit/plugins/<ns>/` (§3) [ORB-12785].

That digest covers `plugin.yaml` alone; the files digest covers the rest of the folder.

**Files digest binding.** A grant covers the code it was given for (STD-05 §R21). `add`,
`upgrade` and `enable` record one `sha256` digest over every file in the plugin's folder in the
grant witness. It covers each file's relative path, executable bit and bytes; a symbolic link or
special file in the folder is a mismatch. Orbit compares the folder with it at every load, and
again before each call: last before an `exec` child or an `mcp` server starts, and before each
call to a running server [ORB-40900].

- *Files changed outside `add` and `upgrade`.* The plugin is inactive and its diagnostic names
  both digests. A runtime that already loaded it refuses the call the same way and ends its
  `mcp` servers. `orbit plugin enable <ns>` grants the files as they are; when `plugin.yaml`
  itself changed, reinstall first. The dashboard's re-enable refuses changed or explicitly ungranted files.
- *Files changed by `add` or `upgrade`.* The command grants the new files when they
  ask for no more permissions and the previous files were granted (or a legacy plugin without a
  file record was enabled). It reports the change with both digests (`code_change` in JSON). A
  widening or ungranted previous files leave the new files ungranted until `enable`. A running `mcp` server
  started from the old files is replaced on the next call.
- *Programs outside the folder*, such as one in `~/.cargo/bin`: a `requires.programs` entry or
  an absolute `backend.command`. The witness records their digests at each consent. A changed
  or unreadable one is reported by `orbit doctor` (`plugin-files`) and `orbit plugin doctor`,
  and the plugin stays active. A followed program's removed version is not reported while its
  link leads to a program the plugin may run. This is a recorded [deviation](./4_decisions.md#a-grant-covers-the-files-in-the-plugins-folder).
- *Grants from before the digest was recorded.* The plugin keeps running and both doctors ask
  for `orbit plugin enable <ns>`, which keeps the recorded permissions. The next `add` or
  `upgrade` records the folder's digest too.

A backend must not write in its own folder; durable files belong in `{{plugin_state}}`. The
sandbox already refuses such writes. For an unconfined backend Orbit sets
`PYTHONDONTWRITEBYTECODE=1`, so that Python does not add a bytecode cache there.

**Write-root admission.** Every rendered `permissions.fs.write` root is normalized
physically (kernel-resolved longest existing prefix plus the missing names), so a symlink
planted in `{{plugin_state}}` cannot pass a root into the install namespace [ORB-12799].
Refused:

- a root that contains the plugin install tree or Orbit's global root;
- any root beneath the global root outside the plugin's own `{{plugin_state}}`;
- a root that contains or lies inside the workspace's `.orbit` or `.git` (compared by path
  component, so `{{workspace}}/.orbit-graph` is fine);
- a root whose path contains `*` or `?`, as given or once its links are resolved: a write
  entry names one exact folder, and the macOS compiler reads those characters as wildcards.
  Linux refuses it too, so a manifest means the same on both.

A write path is resolved once, when the profile for a start is built: these checks, the
operator's roots, a calling agent's rules and the sandbox rule all use that one path. A link
in the path can change before the child runs. The start then refuses (`now resolves to …
rather than the granted …`), and the next start resolves and checks the path anew.

The rule runs at `orbit plugin validate`, registration (against a synthetic workspace) and
call time (against the real one). An `fs` grant therefore cannot reopen `bin/`,
`plugins/.grants`, another plugin's tree, workspace control files or Git hooks.

*Links.* A `read` or `write` root may be reached through a symbolic link made where the
plugin cannot write. The broker follows the path one link at a time, continuing with each
link's target, and asks at every link whether the folder holding it is plugin-writable (the
plugin's state or a granted write root; for a `write` root also the workspace). Such a link
must resolve, and both it and the root it grants must stay inside that folder. A path
through more than 40 links, the Linux lookup bound, is refused, and so a loop is. A `write`
root below the workspace or the plugin's state may pass through no link at all.

**Exact-file write admission.** `permissions.fs.write_files` requests writes to
existing regular files, separately from directory roots in `fs.write`. It uses the
same templates, `fs` consent (including scoped `fs=<root>` grants), digest binding,
certification and upgrade re-consent. Omit the list when unused; empty, missing or
non-file paths refuse rather than materialize a file or grant its parent. The exact
file must be user-owned, have one hard link, and have no other-write bit; a group
write bit is accepted, because a checkout made under umask 0002 is group-writable and
the grant gives the plugin nothing the group does not already hold. Its ancestors
must be directories owned by the user or root: an other-writable one must be sticky,
and a group-writable one must be the user's own or sticky. The physical path may not
traverse symbolic links; use the physical spelling (for example `/private/tmp` rather
than macOS's `/tmp` alias). Orbit opens each component without following links and
validates the opened file, then repeats admission before spawning and refuses the
spawn when the file now resolves elsewhere.

*Workspace root files.* A grant such as `{{workspace}}/AGENTS.md` lets a mutating
plugin (the constellation `standards` sync) rewrite one file at the workspace root;
in a managed run `{{workspace}}` renders to the task worktree, so the grant reaches
that worktree's file. The leaf, and only the leaf, may be a symbolic link when the
call has a workspace: the link must sit inside it and its target must resolve to a
safe regular file inside the same workspace, outside `.git` and `.orbit`. The
resolved target (the file a repository's `AGENTS.md` links to) is what
both platforms grant, so a write through the link reaches it and the link itself
stays. A link whose target leaves the workspace, is missing, or lands in `.git` or
`.orbit` is refused, as is any link without a workspace. Because an exact-file grant
admits only an existing file and a conformance workspace starts empty, `orbit plugin
test` creates each `fs.write_files` entry that renders inside its scratch workspace
(outside `.git` and `.orbit`) as an empty owner-only file before admission. We chose
this over a `{{workspace}}` directory grant that carves out `.git` and `.orbit`:
that grant would also open every other root file and every file or directory
created at the root later, where the need is one named file. Following the final link is a
deliberate departure from STD-05@1 §R7, recorded in [4_decisions.md](./4_decisions.md). [ORB-25145]

Protected install, Orbit state and workspace metadata boundaries apply to exact files too. A scoped grant covers a requested file
only when it names that file or an ancestor directory; a descendant never grants a
directory beneath the file. File replacement/creation and atomic rename require a
separate directory capability. macOS emits a `subpath` rule rooted at the file itself,
which matches only that file because a regular file has no descendants; Linux binds the
existing inode. Neither turns the request into a parent-directory grant. Any path
component (the file or an ancestor) containing `*` or `?` is refused at admission: the
macOS compiler reads those characters as glob patterns, so `grant?` would also allow
`grantX`. Existing
platform scratch permissions remain unchanged. Adding a file or changing its resolved
config destination requires re-consent; old manifests omit this field and retain their
previous permissions and digest representation.

### 4.2 Execution protocol

`exec` backend — one process per call, current dir = caller cwd. The inherited baseline
allowlist is `HOME`, `LANG`, `LC_ALL`, `LOGNAME`, `PATH`, `SHELL`, `TERM`, `TMPDIR`, `TZ` and
`USER`, each only when present. Orbit also forwards its recognized execution-envelope names
when present (`ORBIT_RUN_ID`, `ORBIT_MANAGED_RUN_CONTEXT`, `ORBIT_AGENT_NAME`,
`ORBIT_AGENT_MODEL`, `ORBIT_SESSION_ID`, `ORBIT_TASK_ID`, `ORBIT_ACTIVE_TASK_ID`, `ORBIT_ROOT`,
`ORBIT_REGISTRY_ROOT`, `ORBIT_WORKSPACE`, `ORBIT_WORKTREE_ROOT`, `ORBIT_SCRATCH_DIR`,
`ORBIT_BIN`, `ORBIT_STEP_INDEX`, `ORBIT_TASK_ACTOR_KIND` and `ORBIT_ACTIVITY_*`). Any
`permissions.env_pass` names the operator grants are copied when available. Other ambient
variables are cleared. Both `exec` and `mcp` apply this admission rule to the caller's
supplied environment: `[execution.env].pass` or `inherit = true` makes a value available
to the caller, but the plugin still needs its own request and `env_pass` grant. A name
omitted by caller policy cannot be recovered from the host environment; the host process
is the source only when no caller environment was supplied. Privilege-bearing Orbit names
such as `ORBIT_OPERATOR` and `ORBIT_WORKSPACE_CLAIM_TOKEN` are excluded even if a legacy
manifest requests them. Orbit then sets:

```
ORBIT_HOST_API=1  PYTHONDONTWRITEBYTECODE=1  ORBIT_VERSION=…  ORBIT_PLUGIN=graph  ORBIT_PLUGIN_VERSION=…
ORBIT_PLUGIN_ROOT=…  ORBIT_PLUGIN_STATE=…  ORBIT_PLUGIN_CALLBACK=descriptor-required
ORBIT_PLUGIN_CALLBACK_FD=3
ORBIT_TOOL_NAME=graph.recommend  ORBIT_TOOL_CWD=…  ORBIT_WORKSPACE_ROOT=…
ORBIT_ALLOWED_TOOLS=orbit.task.show,orbit.search  ORBIT_PROC_ALLOWED_PROGRAMS=git
```

`ORBIT_PLUGIN_CALLBACK_FD` names the inherited descriptor carrying this backend's host-issued
callback credential; its value is `3`, and the value itself is not a credential. Descriptor `4`
is the route on which the host runs a confined backend's calls; no variable names it. Keep
both open in the backend and any descendant that needs callbacks: without `3` the credential
is lost, without `4` a call the host must run is refused. The host no longer issues
an environment token as a callback credential. `ORBIT_PLUGIN_CALLBACK` carries only a
non-secret marker: without a valid descriptor it causes refusal, including after an
unsandboxed descendant detaches from its original process tree. It grants no authority.

stdin:  `{"schema_version":1,"tool":"graph.recommend","input":{…},"context":{"workspace_root":…,"agent":…,"model":…,"config":{…},"task_id":…,"job_run_id":…,"binding":…,"secrets":{"<name>":{"value":…,"version":…}}}}`

`context.secrets` is present only for a plugin that declares `spec.secrets` and holds the ones
that are set (§3, "Plugin secrets").
stdout: `{"ok":true,"output":{…}}` or `{"ok":false,"error":{"code":"…","message":"…","retryable":false,"detail":{…}}}`,
either optionally with `"secret_updates":{"<name>":{"value":…,"expected_version":…}}` to rotate
a `rotatable` secret (§3, "Plugin secrets").

**Call identity.** `context.task_id` and `context.job_run_id` (the same keys in an `mcp`
call's `_meta.orbit`) name the managed activity the call serves, so a backend that authorizes
its own writes can match them against a policy enabled for that task [ORB-13115]. Both keys are
always present; both are `null` for an interactive call — a person's `orbit tool run`, an
unmanaged `orbit mcp serve` session, the dashboard. `task_id` is also `null` for a run step
that serves no task. Orbit takes them from the dispatch, never from tool input:

- A job step that calls a plugin tool (`plugin.tool_call`) gets the run the dispatcher is
  executing and the task its run input names: the first non-empty of `task_id`, `task.id`, or
  the entry of a `task_ids` list that has exactly one entry. A `task_ids` list with two or more
  entries names no task. Orbit never picks an entry by position, so the call's `task_id` is
  `null`. A CLI agent step uses the same selection for the `ORBIT_TASK_ID` it exports; for a
  multi-task list it exports none and strips any inherited value, so its nested calls have no
  task. The step's `input` for the tool does not contribute.
- A mutating `plugin.tool_call` in a `spec.task_delivery` job, or any `plugin.tool_call` that
  supplies `workspace_path`, is a separate path. It binds to the run's authenticated
  `worktree_setup` checkout and must name exactly one task (§4.5, "Worktree binding for
  deterministic delivery calls"); a multi-task input fails closed before the plugin starts.
  When it binds, the worktree, run and task of that binding replace the ordinary values above
  for that call. Calls outside that path keep the ordinary identity.
- A CLI agent's nested `orbit tool run` or `orbit mcp serve` gets `ORBIT_RUN_ID` and
  `ORBIT_TASK_ID` from the run envelope Orbit stamped into the agent's environment, honored
  only with `ORBIT_MANAGED_RUN_CONTEXT` set — the boundary that already scopes reservation
  owners and MCP audit correlation. Without the marker the call is interactive.
- A call a run's plugin broker executes gets the run and task from the broker's own dispatch
  record, never from the request or the calling process's environment
  ([specs/agent-call-broker.md](./specs/agent-call-broker.md) §4.4). Nested CLI and MCP plugin calls
  reach it when `ORBIT_PLUGIN_BROKER` is set.

A `task_id` or `job_run_id` in the tool's arguments reaches the backend as input and nothing
else. Read identity from `context`, not from the forwarded `ORBIT_*` environment names, which
are present only when the calling process has them.

Trust level: host-attested for in-process calls and authenticated for brokered calls. An
in-process nested call reads process environment, which an agent with a shell can change.
When `ORBIT_PLUGIN_BROKER` is set, nested CLI and MCP plugin calls instead reach the run's
broker. It authenticates the sandbox peer and supplies the run and task identity from its
own dispatch record, independent of the nested process's `ORBIT_*` variables. Inside a
sandboxed agent run a nested process without the broker variable has no in-process path: the
sandbox masks plugin state and secrets, so the call is refused `plugin_broker_unavailable`
before any backend spawns. Unsandboxed runs and hosts without a broker keep the in-process
path and its host-attested trust level.

No routine or auto-task id is sent. The run's trigger records the routine host-side, but
neither the dispatcher's activity context nor the managed-run envelope carries it, so Orbit has
no attested value to pass. A backend must not accept one from tool input instead.

**Run bindings.** `context.binding` (the same key in `_meta.orbit`) is the owner-issued run
binding of the run the call serves, or `null`. A run binding is a named set of opaque strings —
`subject`, `role` and `mandate` — that the owner's global `config.toml` declares under
`[run_bindings.<name>]` with a `ttl`, the one workspace it may be issued in, the one plugin
namespace allowed to read it, and the dispatchers allowed to issue it (`operator`,
`routine:<name>`, `job:<name>`). Orbit interprets none of the strings. Role semantics stay in the
plugin's protected owner-side config, `[roles.<role>]` in `~/.orbit/protected/<ns>/roles.toml`. Orbit
only digests the role definition. The binding's `revision` is `sha256:<hex>` of the canonical
entry plus that role definition. A workspace `config.toml` cannot set `[run_bindings]`, nor
`[plugins.<ns>.roles]` for a plugin a global binding names; both are refused at load
([config reference](../../config/14-extensions.md#declare-run-bindings)).

- **Scoped calls.** Optional `tools` narrows the existing activity policy. An empty list denies all.
  Only the owner may serve the call. Check the run, resolved actor, expiry, revision and exact
  operation before dispatch, including broker shortcuts. Intersect callback permissions with
  the same list. Process one external effect per newly authorized invocation. A backend must
  return a failed publication and obtain a new call for a retry, since a prior snapshot
  cannot authorize another effect. Never cache results or replay a prior authorization.
- **Role snapshot.** Read each protected file once per resolution. Issue and revalidate
  against the SHA-256 of the selected role. Send only its compact JSON string as
  `role_json` and its lowercase digest as `role_revision` to the intended namespace.
  Sort keys recursively by UTF-8 bytes and retain array order. Reject datetimes and
  non-finite numbers. Never persist the role body in the run or audit.
  [Generic bytes](fixtures/role.json) hash to `520b0ee7767811bf81fa87cae9405d2918f1206a5a1cacf695a90817f7f7f861`.
  [Advisory bytes](fixtures/advisory.json) hash to `ab0ef915eb8e0268fd7e69ed2a8d2de38553cc4851a481dac06b5cf479586110`.
  Both omit a trailing newline.
- **Issue.** Only an authorized dispatch issues a binding: the operator's own
  `orbit run job --binding <name>`, a run the named routine fires with `binding` in its job
  input, or a child a parent run of the named job dispatches with `binding` in its input. The
  submission path every surface funnels through resolves it against the owner config and
  removes the `binding` key from the input, so the stored input, a resume, a replay and a child
  never carry it. Any other dispatch that names a binding is refused with
  `run_binding_dispatch_unauthorized`, including MCP `orbit.pipeline.invoke`, an agent's nested
  `orbit run job` and a foreground run. Other refusals are `run_binding_unknown`,
  `run_binding_missing` (no role definition) and `run_binding_workspace_mismatch`.
- **Record.** The issued binding is written beside the run, in the run's insert transaction, and
  never updated: `id`, `revision`, `workspace`, `plugin`, `subject`, `role`, `mandate`,
  `issued_at` and `expires_at` (`issued_at` + `ttl`). The `actor` (`crew`, `model` and
  `provider` of the run's resolved crew) is stamped once that crew resolves, and is `null` before
  and for a run that dispatches no agent. `orbit run show` prints it with its state, and
  `orbit run show --json` carries it as `run.binding` with `state` set to `active`, `expired`,
  `revision_changed`, `missing` or `run_ended`.
- **Deliver.** A plugin call receives the record only when the call reaches Orbit with a
  host-attested activity — a dispatcher's `plugin.tool_call` step, or a nested agent call its run
  broker executes — and only when the plugin's namespace is the binding's. Every other plugin, an
  interactive call, a call whose run identity came from the environment, a callback through a
  backend's host callback session and an unbound run get `null`. Tool input, environment
  variables and the checkout cannot supply, alter or widen it: the host discards any value on the
  call context and reads the record by the host-attested run id.
- **Deny without fallback.** Before each delivery the host re-reads the record and the owner
  config. A bound run's call to the binding's plugin is refused with `run_binding_expired` after
  `expires_at`, `run_binding_revision_changed` when the entry or its role definition changed,
  `run_binding_missing` when either was removed or the record cannot be read, and
  `run_binding_run_ended` after the run ended. It never proceeds as an unbound call.
- **Pre-commit recheck.** `context.binding` (and `_meta.orbit.binding` for `mcp`) is a tool-entry
  snapshot carrying a fresh host-minted `invocation_id`. A plugin staging an external effect may
  re-evaluate live owner authorization immediately before commit over the existing authenticated
  host route (`fd 4`, `PLUGIN_HOST_ROUTE_FD`), opened automatically for bound invocations with no
  `orbit_tools` or other additional grant. The backend sends one end of a fresh `UnixStream` pair
  via `SCM_RIGHTS` over fd 4, writes a 4-byte big-endian length-prefixed JSON frame
  `{"schema_version":1,"tool":"orbit.run_binding.recheck","input":{"invocation_id":"<id>"}}`, and
  reads a 4-byte big-endian length-prefixed reply frame whose `output` carries only the current
  verdict and typed reason: `{"verdict":"allow"|"refuse","reason":"current"|"changed"|"expired"|"revoked"|"replayed"|"ended"|"unreachable"}`.
  `orbit.run_binding.recheck` is not an agent tool and rejects any caller-supplied run, binding,
  actor, workspace, role or operation fields. The host binds the check strictly to the original
  invocation, actor, run, plugin, operation, workspace, binding, role and plugin manifest; consumes
  the invocation's single-use recheck slot atomically (refusing second or prior-invocation checks
  as `replayed`, post-call checks as `ended`, and unauthenticated/unbound routes as `revoked`);
  and re-evaluates the original operation on its issuing owner (never a replica or worker). A
  long-lived `mcp` session isolates bound runs by `(run_id, binding_id)` and arms its slot only
  while `tools/call` is in flight. Any missing route, socket error, timeout, unanswered refusal or
  malformed reply fails closed as `refuse` / `unreachable`, and only `verdict: "allow"` paired
  with `reason: "current"` permits commit.
- **Remaining check-to-commit race.** The pre-commit recheck narrows the window between staging
  and commit, but does not eliminate the residual time-of-check-to-time-of-use (TOCTOU) race
  between the owner emitting `allow` and the external target completing its commit. A binding can
  still expire, change, be revoked, or belong to a run that ends in that interval, and the host
  cannot participate in an external target's transaction. Backends targeting external systems that
  need stronger commit safety must combine this recheck with target-side conditional writes,
  compare-and-swap fences, or idempotency guards.

A backend that acts for an office checks `context.binding` and treats `null` as no office. This
standard configures no binding.

An error requires non-empty string `code` and `message`. `retryable` is a boolean and defaults
to `false` when omitted; it says whether repeating the identical call can succeed. `detail` is
optional JSON for actionable facts. Orbit retains it only when its serialized JSON is at most
16 KiB; a larger detail is omitted while the code, message and retryable value survive. Orbit
does not forward unknown error fields. A malformed error object remains an ordinary Execution
error, as does a process or protocol failure. For an `mcp` backend, the equivalent is a
`tools/call` result with `isError: true` and the same error object in `structuredContent`; a
single JSON text content item is also accepted. Plain text errors remain Execution errors.

Orbit forwards a valid plugin error as MCP `isError: true` with `structuredContent` containing
`code`, `message`, `retryable` and any retained `detail`. `orbit tool run <ns>.<verb>`
exits non-zero and writes the same JSON object to stderr; stdout is empty. A call using the
deliberate `ORBIT_OPERATOR` override records the override in the audit trail and at debug
log level; stderr carries only the JSON object at the default level.

Non-zero exit, non-JSON stdout, or output failing `output_schema` is a tool error; there is no
partial success. Timeout is `backend.timeout_ms`, capped by the host's
`PLUGIN_TIMEOUT_CEILING_MS` (300000 ms). `orbit plugin validate` warns when the configured
timeout exceeds that ceiling.

`mcp` backend — Orbit spawns the plugin's stdio MCP server once per *caller context* per
runtime, keeps it alive, proxies each `<ns>.<verb>` as `tools/call`, and refuses to start if
the server's `tools/list` disagrees with the manifest's `tools:` (names and schemas). Orbit is
the only client; the plugin never listens on a socket.

- **Caller context = workspace × allowed-tools intersection.** A child is bound to a workspace
  by its cwd, `ORBIT_WORKSPACE_ROOT` and its `{{workspace}}` write roots, and one runtime
  (`orbit clock tick`, `orbit mcp serve`) serves several workspaces. Both halves key the
  session, so no call is proxied to a child confined to another workspace or allowlist
  [ORB-12820].
- **Per-call context travels on the request** under `params._meta.orbit`, because a shared
  child serves every tool and every call. `ORBIT_TOOL_NAME` is absent for an `mcp` child.

  ```
  {"name":"recommend","arguments":{…},
   "_meta":{"orbit":{"workspace_root":…,"agent":…,"model":…,"config":{…},"task_id":…,
                     "job_run_id":…,"binding":…,"tool":"graph.recommend","secrets":{…}}}}
  ```

  The plugin's declared secrets ride here too, read for each call and never placed in the
  child's environment (§3, "Plugin secrets"). A server rotates one by answering with
  `result._meta.orbit.secret_updates` (same shape as the `exec` field).

- **Orbit answers server-initiated requests**: `ping` with `{}`, anything else with JSON-RPC
  `-32601` (Orbit declares no client capabilities). A server waiting on an unanswered request
  would otherwise be killed at the deadline [ORB-12820].
- **One lock per session.** The backend lock covers only the session map, so a long call in
  one workspace does not block another workspace's call or liveness check.

**Input validation.** Orbit compiles each declared `input_schema` at load and validates calls before dispatch to either backend. Violations return an invalid-input error that names the declared top-level argument that failed, with its declared type, allowed values or limit, and lists the declared argument names (a cut-short list says how many it omits). Caller values, undeclared keys and nested paths are never included. A tool without an input schema passes its input through; plugin backends remain responsible for their own checks. JSON Schema controls whether extra properties are allowed.

**Advertised input schema.** MCP `tools/list` advertises a tool's declared `input_schema` as
written — `enum`, `const`, `default`, bounds, `minLength`, `description`, `required`,
`additionalProperties`, `$defs`/`$ref` and combinators included — not the flat parameter list
`orbit tool show` prints. For a `workspace`-scoped tool Orbit adds only its `workspace` selector:
a property (which `additionalProperties: false` then admits), required in an unbound session,
and stripped before the call reaches the plugin. A tool that declares no `input_schema` is
advertised as an empty open object. The keywords not carried as declared:

| Keyword | Advertised as | Why |
|---|---|---|
| root `type` | `"object"` | MCP's `inputSchema` must be an object schema and `tools/call` arguments are always an object |

A root keyword that constrains property names or counts (`propertyNames`, `maxProperties`) is
carried too, so it also constrains the injected selector; a plugin using one must admit
`workspace`.

**Callbacks.** A backend reaches Orbit only via `orbit tool run` or MCP `tools/call`, for
tools in `permissions.orbit_tools` ∩ granted ∩ reachable by the spawning caller
(`ORBIT_ALLOWED_TOOLS` echoes this, as information only). Identity is a host-issued session: at
spawn the host writes a record under `{global_root}/state/plugin-callbacks/` (plugin, pid,
start time, tool ceiling, token) and hands the backend an open descriptor on that record,
normally fd 3. Both entry points authenticate the descriptor and enforce the recorded
install. `ORBIT_PLUGIN` and the retired `ORBIT_PLUGIN_CALLBACK` token are not the current gate.
A confined backend's nested `orbit` runs no host-run tool itself: it hands the call to the
host that spawned the backend, which decides, runs and audits it (**The host runs a confined
backend's calls**, below). The call stays the backend's: the host's own terminal,
`ORBIT_OPERATOR` and session decide none of it, so a task write on this route never has an
operator's authority, and its artifacts carry no operator stamp.

**The session carries the caller's ceiling.** One plugin is reachable from callers with
different allowlists, so a name-only gate would admit the whole manifest list [ORB-12801].
Both workspace-scoped and global-scoped plugin calls enforce the managed caller's activity
allowlist or deny policy inside the audit boundary. A global call needs no workspace runtime:
it carries the trusted activity policy into its execution context and records policy refusals
in the global audit store. The backend's callback ceiling intersects its manifest permissions
with that same allowlist and removes tools the activity denies, including wildcard matches.
The intersection is taken per action: a manifest family that the caller, the run binding or
the deny list admits only partly contributes just the `family:action` names admitted (a
manifest `orbit.run` against a caller allowing only `orbit.run:show` yields
`orbit.run:show`), and a family survives whole only when every action does. The child's
`ORBIT_ALLOWED_TOOLS`, the minted ceiling and the `mcp` session key all read that one list.
Every callback is decided by **recorded allowlist ∩ session ceiling**, both consulted per
call and intersected per action the same way, neither read from the child's environment:

- The *recorded* half (row `enabled`, grants, `permissions.orbit_tools` from the install tree)
  is re-read on every callback, so revoking a grant, disabling or narrowing the manifest stops
  a running backend at its next callback.
- The *session* half is fixed at mint and never rewritten, so nothing done to the row
  afterwards (re-grant, widening upgrade, a backend rewriting its tree) widens a live child.

**Session record schema.** Current records use `schema_version: 5` and serialize the plugin's
name, version and manifest digest; the tool ceiling fixed at mint; the record's own token,
which names its file; the child's pid and start time (zero until bound); the sandbox workspace
root and whether the child ran unconfined; a report scope, `plugin-session-` and sixteen random
hex digits, which names the session in the host's `caller_reports` and is no credential; and,
when known, the spawning caller's workspace id,
writer label and decision-apply provenance, which are provenance only. The ceiling dates to
version 2 and the token to version 3. The reader accepts schemas 5 and 4, the numbers of the
retired application-consent records: a member of that era the current record does not declare
(an application invocation or pin) is ignored and grants nothing, so such a record authorizes
exactly its ceiling. A record with no ceiling or a schema this host cannot read is refused and
counted stale: `orbit plugin doctor` reports it and the next session mint's sweep removes it
[ORB-12879]. Incomplete JSON is left alone, since a record is briefly empty between open and
its single write. A record may take at most 8 KiB: mint and every in-place rewrite measure it
with the widest possible pid and start time and refuse one that could outgrow the bound once
bound, before it is published, and both the descriptor and the ancestry readers refuse a
longer record.

**Every other CLI command is refused.** The CLI resolves the callback session once, before it
pins a generation or opens a runtime. A recognized plugin child may run only `orbit tool run
<tool>`, its `orbit <ns> <verb>` spelling (§4.6), and `orbit mcp serve` (whose `tools/call`
hits the same allowlist). Everything else, including `orbit update`, is `policy_denied` before
any part runs; refusal is the default a new command inherits [ORB-12876]. A backend that needs
a read a refused command offered requests the serving tool instead:

| read | tool | entry point | also needs |
| --- | --- | --- | --- |
| `orbit workspace list` | `orbit.workspace.list` | MCP `tools/call` only — workspace discovery is owned by the MCP server ([federated-mcp](../federated-mcp/1_overview.md)) | — |
| `orbit run show <id>` | `orbit.run` action `show` | `orbit tool run` or MCP | the `operator` capability |
| a run's commit and landing for one task | `orbit.task.show` with `field: "delivery"` | `orbit tool run` or MCP | — (bounded host evidence; no `operator`) |

Cross-host callbacks through `orbit tool run` are unsupported [ORB-21384]. A
`network` grant and `ssh` in `requires.programs` do not grant access to the
host’s SSH credentials.
This includes a registered remote host addressed through `--host <host> --workspace <name>`
and an id-only tool call whose task prefix belongs to that host (without an explicit
workspace or root). Both are refused with `policy_denied` before SSH discovery
or delivery [ORB-21774].
The error names the destination; a plugin-attributed `WARN` records the tool, destination
(in the `workspace` field) and refusal, as for a direct remote selector. A confined backend
has no log file, so its `WARN` reaches stderr only; an unconfined one writes `orbit.jsonl`.

**Workspace addressing.** A CLI callback uses the same `workspace` selectors as any
`orbit tool run` (name, `ws_*` ID or checkout path), but a confined backend only covers the
workspace the host bound its backend to. The host records that root in the callback
credential for both exec and MCP backends, along with whether the effective profile
is unconfined. Backends the host spawned with the `unsandboxed` grant retain
cross-workspace local calls. A selector for another local checkout is
refused before runtime bootstrap or any selected store open, with
`callback_workspace_outside_sandbox` [ORB-21432]. The error names the selector and explains the
sandbox limit; a `WARN` on stderr records the plugin, tool, selector and code. Changing cwd
does not change the host-recorded binding. Sessions minted before
that binding was recorded must restart their backend before using an explicit
workspace selector: preflight cannot prove which checkout their sandbox covers.
This preflight refusal precedes
the persistent CLI audit guard; same-workspace callbacks still pass through the
recorded allowlist and session ceiling, and the host runs and audits them (below).

A `hm_*/ws_*` selector is decided by the host it names:

- This machine's own ID names a local workspace, subject to the same checkout preflight.
- For `orbit tool run` and a plugin's `orbit <ns> <verb>`, a host registered with `orbit host add` is refused before any SSH attempt with `policy_denied`. The error names the selector and explains that cross-host callbacks are not supported from confined plugins. A `WARN` on stderr records the plugin, tool, selector and refusal. This is a preflight refusal, before the runtime’s persistent CLI audit guard opens. Local callbacks still use the recorded allowlist and session ceiling.
- A host this machine does not list is refused before the selected workspace is opened, with `invalid_input` naming the host.

For ordinary clients, MCP `tools/call` takes the same selectors. A host-qualified selector there goes through the MCP server's federated router, which refuses a machine it does not list with `unknown_selector` before contacting any destination, a host that does not answer with `unreachable_destination`, a host that answers without the workspace with `stale_route`, and an ambiguous workspace name with `unknown_selector`. (`unknown_host` belongs to the distinct explicit host-resolution entry point `host_workspace_selector`, not to `tools/call` selector routing.)

**Credential binding.** The descriptor must hold a current session record whose token names
the same device and inode in the host-owned session directory; a forged file is no credential.
The descriptor survives `setsid`, `exec` and a cleared environment when the backend keeps it
open. `ORBIT_PLUGIN_CALLBACK_FD` selects the descriptor number, defaulting to 3. The host
route below is always descriptor 4.

**The host runs a confined backend's calls.** A confined backend's process tree is granted
no Orbit store (§4.3), so its nested `orbit` changes none. The registration split that
decides what a sandboxed agent's nested `orbit` sends to its run's broker
([specs/agent-call-broker.md](./specs/agent-call-broker.md) §4.2) decides this too: a tool the
split runs on a host is run by the host that spawned the backend, which already holds the
session it minted and runs outside the plugin sandbox. That host is whichever process started
the backend: an operator's `orbit tool run`, an MCP server, a dashboard, a deterministic step
or a run's broker. One predicate, the confined callback holder (`CallbackHolder` in
`crates/orbit-tools/src/plugin/callback/host_route/mod.rs`), tells such a process apart, and
`StoreHost` in `crates/orbit-runtime/src/base/store_host.rs` is the one place a process learns
that another owns the stores, for this route and for the run broker alike.

- **The route.** When a session's ceiling names any tool, or a bound invocation needs its
  pre-commit recheck, the host hands the backend one end of a datagram socket pair on fd 4 and
  keeps a server on the other for the session's life. A call is one stream connection: the
  nested `orbit` passes one end of a fresh `UnixStream` pair over fd 4 as `SCM_RIGHTS` and
  writes one length-prefixed JSON frame, `schema_version: 2`, carrying the tool, its input, the
  workspace the child resolved, the entry point that received the call (`cli` or `mcp`) and an
  invocation key the child generates. The route carries no identity: possession proves only
  descent from this backend, which the credential on fd 3 already proves.
- **The host decides.** The nested `orbit` first applies the recorded allowlist and the
  session ceiling itself, so a refusal costs no round trip. The host then answers under the
  session it minted, never one the frame names. It re-reads the recorded install, so a
  revoked grant stops the next call. It refuses a tool outside the ceiling, a tool the split
  does not run on a host, a tool that belongs to a plugin other than the session's own, and
  a call resolved in any workspace but the one its own runtime serves. A call it admits goes
  through the same dispatch, governed row and capability chokepoint as any identified
  callback, with the plugin as the caller. The host process's own operator override,
  terminal and agent envelope never decide it, and the call carries no capability grant: it
  is decided as the unmanaged local `orbit tool run` the child made.
  The three plugin tool rows (§4.1) name that caller an agent, so a read-only tool of its
  own plugin runs, and a mutating one runs only with a consented `agent_callable`
  declaration. Every other capability-governed call is refused: a plugin mutation the
  operator kept, an operator-only built-in, the resident-grant request. Agent and model
  overrides the child passed are dropped, since the caller is the plugin.
- **Only its own plugin's tools.** A confined child registers another plugin's row inactive
  (§4.3), so its `orbit` names only its own plugin's tools. The host holds a backend to the
  same reach: it refuses a routed call of a tool the registry binds to another plugin,
  before `accepted` and unanswered, whatever the session ceiling names and whoever started
  the backend. The owner is the plugin name the registry bound the tool to, compared with
  the name the session records; the frame names neither.
- **One audit row, the host's.** The host writes the call's row with its own pid, the plugin's
  name, the entry point the child named (`run` or `run-mcp`) and the child's key as the call
  id. The child writes none.
- **Two answers.** The host writes `{"schema_version":2,"accepted":true}` once it admits a
  call, then dispatches, and the final frame follows. A child whose stream ends cleanly
  before `accepted`, or whose request did not fully leave, knows nothing ran. One that saw
  `accepted` and lost the final frame, or whose read failed or wait ran out before any
  frame, fails with `outcome_unknown`, naming its key so the host's row can be found, and
  never runs or sends the call again.
- **Bounds.** At most four calls run at once and sixteen wait; a connection beyond that is
  refused as busy, retryable. A route that stops accepts no more, gives running calls five
  seconds, then leaves them to finish on their own with a warning: their rows are already
  reserved and the child is gone.
- **What stays in the child.** Tools the split runs in the caller (its caller-side built-ins
  and every external tool, which have no sandbox but the caller's) and the server-global tools
  the nested MCP server answers in process (`orbit.workspace.list`). The child opens every
  store write-free for them (§4.3) and reports what it ran or refused to its host, below.
- **`orbit.pipeline.wait` is refused** for a confined backend, with `policy_denied`. Its wait
  loop sleeps in the caller and each status check is the host's to answer; no route carries
  that check, and the child must not poll its own stores. A plugin that waits on a run polls
  a read its host answers, such as `orbit.task.show`.
- **A host with no workspace.** A backend started for a host-global plugin tool has a host
  whose dispatch serves no workspace. Its route admits exactly what that dispatch runs,
  host-global tools of the backend's own plugin, and refuses a workspace tool by name. An
  admitted plugin tool then meets the capability rule above like any other: read-only or
  opened to agents, it runs, and the server's own session grants never decide it.

**Reports.** A confined child keeps no audit row of its own. What it ran or refused itself (a
caller-side tool, a refusal before dispatch, an unknown outcome, a plain command refused for a
plugin child) it sends over the same route as a `report` request, as a process beside a run
broker reports to that broker. The host stores it in `caller_reports`, apart from the
authoritative rows it writes for calls it ran: `report_scope` is the session's report scope,
`report_key` the child's key, the role `plugin:<name>`, and `peer_pid` empty. Workspace, task
and run are the host's own, when it has them; no run or peer is invented for a call made
outside a run. Text is bounded and redacted as the broker's
reports are, one row is kept per scope and key, and a success is stored only for a call that
can run in the caller. A report has one answer, written after the host stores it, so a whole
report with no answer is an unknown delivery under its key, never one that did not arrive, as
on the broker path. A session from before the report scope existed, and an unconfined
session, cannot report.

**An unconfined backend runs its own calls.** A backend the host spawned with the
`unsandboxed` grant is not confined, and the guarantee above is about a confined process. Its
nested `orbit` opens the stores for writing, runs its tools and writes its rows itself, and
keeps cross-workspace local calls. It hands the host only the decision-channel callbacks
(`orbit.decision.digest`, `orbit.decision.submit` and the plugin raise), which read core's
decision-channel store that no plugin child reads (§4.3), and the pre-commit recheck. Its host
refuses any other tool on the route.

**The recheck keeps its own frame.** `orbit.run_binding.recheck` stays the one-frame
`schema_version: 1` exchange documented above, which backends speak directly. Opening fd 4
for it never admits a tool call: every call is still gated on the session's
`effective_tools` ceiling before dispatch.

**Hold the passed end until the host answers.** On macOS a socket that only an in-flight
rights message refers to can be emptied by the kernel's collector of unreachable sockets,
and the host then reads the end of a stream whose request was written in full. The nested
`orbit` keeps its copy of the end it passed until the host's first frame arrives, and a
backend that speaks the recheck itself must do the same. The host ends every stream it lets
go of by shutting it down, so a caller still holding that end reads the end at once. A host
that dies before its first frame is noticed on macOS only when the call's wait runs out.

The retired environment token and process ancestry never authorize a callback. A caller
presenting only the old token, or matching a live backend session without a valid descriptor,
is refused even when the session directory is readable. Start time is checked when a scan
matches a record, rejecting pid reuse.

**A confined child with no credential is refused, not promoted.** Backends cannot list
`state/plugin-callbacks/` (§4.3), so a caller that cannot is inside a plugin sandbox and, with
no valid descriptor, is refused on both entry points. Clearing the child environment
(`env -i`) retains identity when fd 3 stays open; closing that descriptor loses the credential.
A confined backend also needs fd 4, its host route.
Identity never reads another process's `environ`.

### 4.3 Sandboxing

Plugin backends run under Landlock (Linux) / `sandbox-exec` (macOS) with the **granted** `fs`
profile, `network` mode and `programs`; a plugin missing a required grant never gets here
(§4.1). A host that can enforce neither refuses to run the plugin. `backend.sandbox: none`
needs the `unsandboxed` grant and is a finding in `orbit plugin doctor` and the dashboard
reliability view.

| Manifest | Grant | Linux (`spawn_under_linux_landlock_boundary`) | macOS (`compile_macos_sandbox_profile` + `append_macos_network_access`) |
|---|---|---|---|
| (always) | — | Plugin root and its own `{{plugin_state}}` readable (the plugin root also executable); host runtime grants (`/usr`, loader, resolver files, `PATH` dirs, tool state) from the shared Landlock host table; the default credential paths (`~/.config/gh`, `~/.ssh`, …) and the unreadable trees below get no grant, carved out of the host grants as well as the granted roots | The compiler's read allow plus its credential denies; the unreadable trees below as `(deny file-read* (subpath …))`, then literal `file-read-metadata` on any denied ancestors needed to reach the child's own state, record and witness; the state is re-allowed as a `subpath` and the two files as `literal`s (last match wins) |
| `permissions.fs.read` | `fs` | Each rendered path as a read tree or file | `(allow file-read* (subpath …))` |
| `permissions.fs.write_files` | `fs` | Each admitted existing regular file, never its parent | `(allow file-write* (subpath …))` rooted at the file, which matches only that file; a name with `*` or `?` in any component is refused at admission |
| `permissions.fs.write` | `fs` | Each rendered path as a write tree, after §4.1 write-root admission; paths without a write grant are read-only. The plugin write boundary handles standalone truncate and requires Landlock ABI 3 even if no write path is granted; older kernels refuse the spawn | `(allow file-write* (subpath …))`, same admission |
| `network: none` (default) | — | TCP bind/connect handled with no rule, refusing every endpoint (needs Landlock ABI 4; older kernels fail closed) | `(deny network*)` |
| `network: loopback` | `network` | TCP left open (Landlock has no address filter) | `(deny network*)` then loopback re-allows |
| `network: any` | `network` | TCP left open | `(allow network*)` stands |
| `permissions.orbit_tools` | `orbit_tools` | The read roots below, and no write rule | No rule of its own: the compiler's read allow covers the same roots, and no write rule is added; the unreadable trees stay denied as in the first row |
| `permissions.env_pass` | `env_pass` | Named vars copied into the allowlisted child env via `allowlisted_child_env`; `ORBIT_*` names are refused by `validate_structure`, so `ORBIT_OPERATOR` or `ORBIT_WORKSPACE_CLAIM_TOKEN` never reach a child | same |
| `requires.programs` | — (resolved at enable) | Each program's recorded path as a read-and-execute file, whatever the caller's `PATH`; also bounded per caller (below) and stamped into `ORBIT_PROC_ALLOWED_PROGRAMS` | The same path as a read `subpath` (the compiler already allows `process*`) |
| `backend.sandbox: none` | `unsandboxed` | No ruleset | No `sandbox-exec` wrapper |

**Declared programs.** Landlock executes only out of the caller's `PATH` directories and
granted roots, so a program off that `PATH` (a `uv` in `~/.local/bin` spawned by a systemd
unit) would get `Permission denied`. Every enabling command (`enable`, `add --enable`, an
upgrading `--grant`, a consenting `sync`) resolves `requires.programs` against
the consenting operator's `PATH`:

- A bare name is searched on `PATH` (absolute entries only, executable regular files only); an
  absolute path is taken as written; a relative path is refused. Either way the **canonical**
  path is what gets recorded, in the grant witness (§3).
- The profile grants each recorded path read and execute, whichever caller (systemd unit, MCP
  server, ssh shell) spawns the backend. The call never searches a PATH for these programs.
- The backend child's `PATH` is prepended with the host's per-plugin program link directory,
  `<global>/plugins/.programs/<ns>/`, which holds one symbolic link per granted bare name
  pointing at its recorded path. The name therefore resolves whatever the file's own name,
  whatever the spawning caller's `PATH`, and whatever symlink layout the operator's `PATH`
  used (an installed `claude` is commonly a link into a versioned tree). Only the host writes
  the directory: the plugin is granted read on it and never write, so it cannot re-point a
  granted name. The links are rebuilt on every backend call, and a link for a name that is no
  longer granted is removed. `orbit plugin validate --render` only names that directory in the
  projected `PATH`; it does not create, repoint or remove the links. A program whose recorded
  path is no longer granted gets no link and adds
  nothing to the child's `PATH`. Absolute declared entries run as written and get no link.
- A recorded path is granted only while it still names that executable: it exists, is an
  executable regular file, is still its own canonical path (a recorded target replaced by a
  link stops matching), and lies outside the unreadable trees below. Retargeting the `PATH`
  alias that resolved to it is different: a pinned grant keeps running the recorded file, and
  only operator-approved follow consent (below) carries a grant to the alias's new target. A path for a name the manifest
  no longer declares grants nothing.
- A changed resolution is a re-consent event: re-running `orbit plugin enable <ns>` records the
  new path and warns with the old and new one. Enable warns when a program cannot resolve or when a
  pinned PATH symlink's updater could remove its recorded executable.
- `orbit plugin enable <ns> --follow <program>` authorizes replacement targets reached through
  the selected PATH symlink for that declared bare name. Repeat the flag for each program to
  follow. The witness stores both the original link and the canonical executable. Before running
  a backend call, Orbit checks the recorded link and any symlink hops against the plugin's
  writable roots and unreadable trees, and checks the resulting executable under the recorded-path
  rules. A backend with no confinement cannot receive follow consent. An unsafe, missing or
  non-executable resolution refuses the call. The host records each accepted target change in
  the witness and in a `plugin.program_follow` audit event with the namespace, program, old path
  and new path. The host link points directly to that executable. An MCP backend with an outdated
  sandbox is replaced before it serves another call in the same context.
- Run host-scoped `enable` without `--follow` to pin the current targets again. The dashboard
  can carry forward existing consent.
- `orbit plugin show` lists each program with its recorded path and whether it is granted.
  `orbit plugin doctor` reports every program of an active plugin that will not be granted,
  including those with no recorded path (unresolved at enable, or enabled by an Orbit that did
  not record them).
- Drift is inspection only. When a bare name now resolves on the inspecting `PATH` to a file
  other than the recorded one (an auto-updated CLI), `orbit plugin show` marks the row with the
  new file and the fix, and `orbit plugin doctor` reports it for an active plugin. A pinned
  grant keeps using the recorded file until it becomes unusable or the operator re-enables the
  plugin. For followed programs, show reports the original link and its current valid target.
  Doctor reports a problem only when the followed grant is unusable. Inspection leaves the
  witness and host links untouched.

**Who bounds the declared programs.** Before a call runs, every `requires.programs` entry is
checked against a bound chosen by who chose the call. The tool context names the caller kind
explicitly (`ToolCaller`). The kind is never inferred from an empty or missing
`proc_allowed_programs`.

- **Agent or unattested caller** (an `agent_loop` activity, the agent call broker, MCP, the
  CLI). When the caller's context restricts programs, every declared program must be on its
  `proc.spawn` allowlist, through the gate `proc.spawn` uses. A direct CLI or MCP caller with
  no restriction imposes none. An activity context with no allowlist denies every program, so
  an agent whose activity does not allow `git` cannot reach a tool whose plugin declares it.
- **Deterministic job step** (a `deterministic` activity, such as `plugin.tool_call`). The
  activity asset fixes the call, and no agent chooses it or its input, so the bound is the
  operator's grant. `plugin.tool_call` reads the plugin's row and grants witness again for the
  call (the row must still be enabled, and its grants must match the witness). Each declared
  program must then have a recorded path that is still granted under the rules above, and the
  witness must agree with the loaded grant on its pinned path or its followed link. When the
  step's activity declares a program allowlist, the program must also be on it. Deterministic
  activities declare none today, so the grant alone bounds them. The refusal names the program
  and the reason. A deterministic action other than `plugin.tool_call` reaches a plugin tool
  with no witnessed grant, so any declared program is refused.
- In both cases `proc.spawn` itself keeps the activity's allowlist, which fails closed when
  absent. A deterministic step widens only what a granted plugin backend may spawn.
- A plugin that declares no programs is unaffected by either bound.

**What `orbit_tools` grants.** A callback starts as `orbit tool run`, which needs
`config.toml`, the recorded install and `workspaces.json` to resolve the call before it hands
it to the host, so the global root and the workspace `.orbit/` become **readable**. Before it
opens state, the nested `orbit` also reads the product marker (`.orbit-product`) in every
physical ancestor of those roots, so each such marker that exists as a regular file is granted
read as a single file and its directory stays unreadable. An Orbit root nested under another
Orbit tree (a managed worktree inside its repository's `.orbit/state/worktrees/`) otherwise
refuses every callback with `storage_access_denied`.

**Nothing under either root is writable.** The grant adds no write rule: not `orbit.db` or its
`-wal` and `-shm` sidecars, the task registry, `state/audit`, `state/logs`, `tasks`,
`frictions`, `state/job-runs`, `state/semantic.db*` or the executable-generation lock files,
and not `bin/orbit`, `plugins/`, `config.toml`, `mcp-callers.toml`, `clock.toml` or the
workspace's `plugins.yaml`, `routines/` and `auto_tasks/`. The host makes every change a
confined backend asks for (**The host runs a confined backend's calls**, above). A confined child's nested `orbit` therefore runs write-free:

- **Stores open read-only**, with bootstrap skipped, as beside a run broker. SQLite still
  tries to create or open a WAL database's sidecars for writing and falls back to reading
  them when the kernel refuses, so reads stay live while the host writes. Where no writer
  has published sidecars the child reads the main file alone, and creates none.
- **The generation is joined as a reader.** The child opens the admission files read-only and
  joins the generation its host recorded. Beside a record it is incompatible with, or with
  no record to open, it is refused: it never writes one, and it is never granted the lock
  files to make joining succeed.
- **No log file.** The child installs no JSONL layer and rotates nothing: the host owns
  `orbit.jsonl`. Its diagnostics go to stderr.
- **No audit row.** What the child would have recorded is reported to its host (**The host runs a confined backend's calls**, above).

**Unreadable trees.** `state/plugin-callbacks/`, `plugins/.grants/`, `state/plugins/`,
`state/plugin-secrets/` and core's decision-channel store `state/decision-channels/` have a
broad read deny for every plugin child, regardless of manifest grants. The last keeps every
channel's token key; a channel's bound plugin receives its own key only as `channel_key` in
`context.secrets`, so nothing in it is granted back. The broker's GitHub run-log cache
`state/github-run-logs/` has the same deny, with nothing granted back: an agent reads a cached
log only through the bounded, redacted `github.run.logs` response [ORB-25955]. On macOS, denied
ancestors of an allowed state tree or single file admit metadata reads
for path traversal, but no directory listing or content reads. Each child gets back exactly its
own session record and own grant witness (single files), and its
own `state/plugins/<ns>` (`{{plugin_state}}`, a whole tree); nothing in the secret store is
granted back (§3). So another plugin's token, witness or state is
unreachable: a confined child loading another plugin's row registers it inactive, and a
credential a plugin keeps in `{{plugin_state}}` is readable by that plugin alone. On macOS each
denied tree also denies `file-write-unlink`, so where a write rule or host scratch covers it, an
entry in it cannot be renamed, moved out or swapped and then read; the plugin's own state tree is
left out of that deny, so it stays deletable where the plugin may write it. A manifest
`fs.read` root that resolves inside one of these trees, outside the plugin's own state, is
dropped from the profile with a warning; no grant re-allows it. Writing `{{plugin_state}}`
still needs an `fs.write` root there and the `fs` grant (§4.1 admission is unchanged). Neither
this profile nor an agent sandbox grants an Orbit store; granting one is a security decision
[ORB-12777] [ORB-12789] [ORB-12798] [ORB-12801]. Agent sandboxes also deny `state/plugins/`,
`state/plugin-secrets/` and `state/decision-channels/` for reads and writes: on Linux a
read-only sentinel directory is bound over each tree, on macOS the profile ends with a deny
for each. A backend an agent calls
is spawned by the run's broker on the host, outside that mask
([specs/agent-call-broker.md](./specs/agent-call-broker.md) §6). `plugins/`, `plugins/.grants/` and
`state/plugin-callbacks/` are not masked. The witness under `plugins/` stays read-only
only because both grant paths compose: `orbit_tools` grants no write, and `fs.write`
admission refuses global-root descendants outside `{{plugin_state}}` [ORB-12778].

**Host-materialized write roots.** A rule binds to an inode, so a grant naming a missing
directory would grant nothing. Granted write directories are created before spawn only at or
beneath exactly two prefixes:

| Host-materialized prefix | Present when |
| --- | --- |
| the selected workspace root (`{{workspace}}`) | a workspace is selected |
| the plugin's own state tree (`{{plugin_state}}`) | always, before every backend launch |

`<global_root>/state` itself is not a prefix, and no Orbit store is one [ORB-12872].
Orbit creates the plugin's state tree even when the manifest has no `fs.write` grant; creation
does not grant writes. The macOS profile uses the physical path of each grant and read carve-out,
including `/private/var` when a temporary root is spelled through `/var`. Metadata-only ancestor
rules permit `realpath` to traverse a denied parent such as `state/plugins/`; they do not permit
listing it, reading sibling files such as `orbit.db`, or entering another plugin's state. A backend
creating a child under `{{plugin_state}}` need only create that child, since a recursive `mkdir -p`
can probe the denied `state/plugins/` parent on macOS.

- Creation never follows links: an escaping `..` root stays absent, a symlinked prefix is
  refused, and a missing tail is created one component at a time, refusing a link or identity
  change in between, so the admitted root and the compiled rule name one directory
  [ORB-12799].
- A granted root outside those prefixes is never created, even with consent; it must already
  exist or the call is refused with a diagnostic telling the operator to create it
  (`the_host_materializes_its_own_write_roots_and_never_a_manifest_path_outside_them`).
- Named write *files* (`permissions.fs.write_files`) are never created by the materializer; an
  absent file yields no grant. Store connections set `PRAGMA temp_store=MEMORY`, so a
  statement journal or temporary table does not need a writable temp directory or a new file
  under the host root.

**Landlock carve-outs.** Landlock has no deny rule, so the unreadable trees are compiled by
granting no ancestor of a denied path and granting each allowed sibling in its own right
(an ancestor granted list-only would still let the child enumerate credentials). Consequences:

- A confined backend can read `{global_root}/config.toml` and recorded installs but cannot
  list `{global_root}`, `{global_root}/state/`, `{global_root}/state/plugins/` or
  `{global_root}/plugins/`.
- A name created directly inside a carved-out directory after spawn is not readable. An
  unreadable tree that does not exist yet at spawn is carved out the same way (its ancestors
  get no grant), so a `state/plugins/<ns>` another plugin creates while a long-lived backend
  runs stays out of reach.
- The session record is granted as one inode, so the host rewrites it in place when binding
  the backend pid; a rename would leave the grant on an unlinked inode.

### 4.4 Audit and provenance

- A plugin whose record is refused at load (grants, install path, build record or files) is audited
  as `plugin.load` / `denied` with the claimed grant set (§3). Only the load pass that first
  meets a refusal writes the row. Later passes in any process add to its count and last-seen
  time in `plugin_load_refusals`, whose `execution_id` names that row. Another plugin, check,
  message or claim (version, grants, install path, manifest digest or build) writes its own
  row at once. A pass that finds the plugin no longer refused ends its refusals, so the same
  refusal returning later writes a new row. While a refusal
  stands, the `plugin-load` row of `orbit doctor` warns, and through it `host_unhealthy` in
  `orbit attention`. `orbit audit stats` lists refusals met in its window.
- Every call goes through the audited dispatch with `ToolEntryPoint` plus
  `plugin: {name, version, manifest_digest}`, where `manifest_digest` is the SHA-256 of the
  `plugin.yaml` bytes loaded for that call.
- A call whose request carried declared secrets records their names in `plugin_secrets` (a
  JSON array); no value is ever written to the row (§3, "Plugin secrets").
- A call whose backend returned `secret_updates` records each name and outcome in
  `plugin_secret_updates` (a JSON object of name to `applied` or `refused`), again without a
  value.
- A bound run's call to its binding's plugin records the binding's `id` and `revision` in
  `plugin_binding`, whether the call was served or refused (§4.2, "Run bindings").
- A bound plugin's pre-commit recheck records a `plugin.run_binding_recheck` audit row with the
  verdict, typed reason, binding `id` and `revision`, plugin and operation (never the role body);
  an audit write failure on an allowing verdict fails closed as `unreachable`.
- Tasks minted by a plugin auto-task carry `plugin:<ns>` beside `auto-task:<name>`; seeded
  definitions carry the provenance header. Removing a plugin never rewrites task history.

### 4.5 Definitions

- **Catalog layer.** Activities and jobs are not copied into the workspace. The plugin layer
  loads after the workspace and the shipped defaults, so a workspace file shadows a plugin's
  and a shipped default is never displaced (L-0060). `orbit run show` prints the resolving
  layer and what it shadowed (`orbit-core/src/app/run/catalog/layers.rs`).
- Routines target `job:<name>` only, and only a job the same plugin ships or a shipped default;
  cross-plugin targets are a load error.
- Plugin jobs may reference shipped activities and their own; a reference to another plugin's
  activity refuses the job's plugin at load.
- A job that creates a task-scoped worktree with `worktree_setup` and completes
  delivery declares `spec.owns_task_worktree: true`. The same declaration is on
  the shipped task PR and local pipelines. It opts the job into delivery-time
  collection after a successful run; the shared collector still requires a
  terminal run, settled task, registered worktree, and clean tree. Jobs omit
  the property by default. Coordinators that only dispatch child jobs omit it.
- **Delivery jobs.** A plugin job can deliver a task through `orbit run ship` and the drain,
  behind the same gate as the shipped pipelines. See "Routing a task to a plugin delivery
  job" below.
- A plugin may declare each activity, job, routine or auto-task name only once within its
  definition type. If an active plugin activity file becomes unreadable, the host withdraws
  that activity and continues resolving the rest of the catalog.
- Activity and job names are unique across active plugins. Loading is deterministic: the first
  valid plugin keeps the name, a later one is refused with a diagnostic naming both.
- An activity whose tool allowlist names a tool the workspace does not register (say, one
  from a plugin that is not installed) is withdrawn from the catalog on its own: a job that
  references it is refused at load with a message naming the activity and the tool, every
  other job keeps running, and `orbit plugin enable` warns [ORB-21453]. One
  plugin's unresolvable
  activity never fails the whole catalog. `orbit doctor` checks configured activity-catalog
  directories; it does not inspect plugin-contributed activity files [ORB-21609].
- Plugin activities are `agent_loop`, or `deterministic` with the one new action
  `plugin.tool_call { tool: <ns>.<verb>, input: {…} }` — the only addition to the closed
  action enums. Such a step may spawn the plugin's granted `requires.programs` (§4.3), even
  though its own `proc.spawn` list is empty.
- Seeded routines and auto-tasks are `enabled: false`; enabling one is the same reviewed edit
  as for a shipped default. Provenance is a `# provenance: plugin:<ns>@<version>` header
  comment, since `RoutineDefinition` and `AutoTaskDefinition` are `deny_unknown_fields`.
- Seeded filenames are `<namespace>-<definition>.yaml`, which is not injective when either part
  contains `-`. The plugin-asset manifest's owner is authoritative: if another namespace owns
  the filename, enabling is refused before anything is written. `--force` may replace an
  operator-customised file of the same plugin; it never transfers ownership.
- A disabled plugin's seeded definitions are skipped through the retired-routine
  reconciliation path with a warning naming the plugin, not load errors. A plugin switched
  off by a workspace toggle is skipped only in that workspace, and the warning says so.
- Listings hide them. `orbit auto-task list`, `orbit routine list`, MCP
  `orbit.auto_task` action `list` and the dashboard's auto-task and routine views omit a definition
  whose provenance names a plugin that is not active where it lives, and leave it out of
  every count and next-fire summary. `--all` / `--include-inactive-plugins` (MCP
  `include_inactive_plugins`, the dashboard's "Show hidden") lists it marked
  `plugin_inactive` with the skip reason; `show <name>` still resolves it. One Core rule,
  `inactive_plugin`, decides both the skip and the hiding, so re-enabling at either scope
  brings the definition back without a re-seed.
- A `[plugins.<ns>]` value the plugin's schema rejects refuses that plugin at load, naming the
  key (§4.9).

#### Routing a task to a plugin delivery job

**Decision (2026-09-27):** A task selects its delivery job with one `delivery:<job>` tag, and
the job declares that it can deliver with `spec.task_delivery`. There is no new task field and
no workspace mapping. A tag already has every task surface (`task add`/`update`, MCP, dashboard,
auto-task templates) and task history, and it names the job, so the audit trail shows which job
a task asked for. A tag → job mapping in workspace config would add a second place to look.
It would also leave nothing on the task to refuse once the plugin that defined the mapping was
removed. A typed task field would do the same job as the tag but change the persisted task format.

- **Job side.** `spec.task_delivery: { modes: [local] }` says a task may select the job
  for those ship modes (`pr`, `local`). A live run of any job declaring `task_delivery`
  holds the delivery slot of every task in its `input.task_ids`. The ship in-flight guard
  reads this declaration, not a list of names. The shipped `task_auto_pipeline`,
  `task_gate_pipeline` and claimed leaves declare `task_delivery: {}`: they hold the slot
  but no task can select them. `task_pr_pipeline` and `task_local_pipeline` declare their
  own mode. `task_delivery` is independent of `owns_task_worktree` above. A delivery job
  that creates its task worktree with `worktree_setup` declares both.
- **Task side.** A task selects a job with one `delivery:<job>` tag. Repeating the same
  tag is harmless. Two different selections, or `delivery:` with no job name, are refused.
  A task without the tag ships exactly as before, through `task_<mode>_pipeline`.
- **Gate.** `task_gate_pipeline` first runs `resolve_delivery_job`, before it reserves
  anything. The step returns the default pipeline, or the selected job when that job
  resolves in the active catalog, is a workflow, and lists the ship mode in
  `task_delivery.modes`. The gate then runs the usual reservation, lock and admission
  checks and dispatches that job. Run history records the child under the plugin job's
  name. Bundled tasks that select different jobs are refused.
- **Refusal, never fallback.** If the selected job cannot deliver, the task is refused and
  never shipped through the default pipeline. `orbit run ship <task>` refuses before any run
  exists. The error names the plugin that ships the job and says whether it is disabled on
  this host, disabled in this workspace, or inactive. When no installed plugin ships the
  job, the error says so. The gate re-resolves the selection. The drain withholds such a task
  from admission as `delivery_job_unavailable` (reported by `orbit run readiness`), so a
  task that stays in `backlog` is not sent to a failing gate on every pass.
- **Worktree binding for deterministic delivery calls.** A mutating `plugin.tool_call`
  step inside a job declaring `spec.task_delivery` — or any `plugin.tool_call` step that
  supplies `workspace_path` — binds to exactly one admitted task and that run's
  authenticated `worktree_setup` checkout before invoking the plugin. The host verifies
  that the run is active, carries a single task ID matching the step's `task_id` /
  single-element `task_ids` and `in-progress` task record, has a completed
  `worktree_setup` checkpoint, and that `workspace_path` is a non-symlink physical
  directory matching that checkpoint, the repository's managed worktree root, the run's
  derived worktree path, and a registered linked Git worktree (never the primary
  checkout). Missing, mismatched, unowned, invalid, or multi-task bindings fail closed
  before any plugin process starts. When authenticated, `ToolContext.workspace_root`,
  `cwd`, `ORBIT_WORKSPACE_ROOT`, `ORBIT_TOOL_CWD`, `context.task_id`, and `{{workspace}}`
  filesystem grants (`fs.read`, `fs.write`, `fs.write_files`) all bind to the admitted
  worktree. Existing `plugin.tool_call` calls outside deterministic task delivery (and
  read-only delivery steps that omit `workspace_path`) keep their existing primary-checkout
  routing.
- A workspace job of the same name shadows the plugin's (the catalog layering above). The
  selection resolves to whichever definition name-based execution would run.

### 4.6 CLI

`orbit <ns> <verb>` is generated from the **top level** of each tool's `input_schema`:

| Property shape | Surface |
|---|---|
| `string` | `--kebab-case <VALUE>`; an `enum` becomes clap's possible values |
| `integer` / `number` | `--kebab-case <N>`, sent as a JSON number; `NaN`, infinities and overflowing literals such as `1e999` are refused |
| `boolean` | `--kebab-case` for true, or `--kebab-case=<true\|false>` (the `=` is required, so a boolean never swallows a following positional) |
| `array` of `string` / `integer` / `number` | `--kebab-case <VALUE>`, repeated |
| `object`, `array` of objects, `array` of booleans, or untyped | `--kebab-case-json '<JSON>'` (so `flags: {type: array, items: {type: boolean}}` uses `--flags-json '[true,false]'`) |
| named in `cli.positional` | also a positional argument, in manifest order; its flag remains — except a JSON-shaped property, which keeps only its `--<name>-json` flag (an object named in `cli.positional` has no positional form) |

- `cli.verb` renames the subcommand; two tools of one plugin may not claim the same one.
  Each `cli.positional` entry must name a top-level property exactly once or the plugin is
  refused. Both are checked against the loaded schema, including `$ref` schemas.
- Nothing is required at the clap level; the `input_schema` is the authority.
- A property whose flag would collide with a CLI-owned flag (`--input`, `--input-file`,
  `--dry-run`, `--explain`, `--format`, `--root`, `--workspace`, `--help`, `--version`) gets no
  flag and stays reachable through `--input`.
- The global `--json` shorthand selects pretty JSON output. A plugin-derived `--json`
  tool-input flag keeps its own meaning; select output JSON before the verb or with
  `--format json` on that leaf.
- `--input '<json>'` and `--input-file` are always accepted and win. The group declares the
  same `CommandOperation` and dispatches through the same `ToolRunArgs` as `orbit tool run`, so
  both spellings are one audited operation. `--dry-run` is accepted.
- A workspace selector naming a registered remote host delivers the call there, as
  `orbit tool run` does, including the refusal of a remote `--dry-run`. The group still comes
  from this host's enabled plugins; `--explain` stays local.
- Only a host-enabled plugin contributes a group. There is no passthrough: an unknown
  `orbit <word>`, including a host-disabled plugin's namespace, is clap's unknown-subcommand
  error. A plugin switched off in the current workspace keeps its group, and a call refuses
  through the audited dispatch with `plugin_disabled_in_workspace`.
  `orbit --help` lists groups under one `Plugins:` heading; with more than ten groups, the
  heading splits into numbered sections, `Plugins 1:`, `Plugins 2:` and so on, each holding up
  to ten [ORB-43305]. `orbit <ns> --help` lists verbs. Those rows and
  each `-h` line show only the first sentence of the manifest description, cut to one line; the
  full description is in `--help` and `orbit plugin show`. A flag's schema description is cut
  to fit its one help line of 100 columns; `orbit tool show <ns>.<verb> --parameter
  <NAME>` prints it whole.
- The tree is built at startup from the enabled `plugins` rows (SQLite opened read-only; no
  enabled row, no manifest read). Each load revalidates the plugin tree and resolves its
  schemas and definition patterns, including when `plugin.yaml` is unchanged. Parsed
  definitions are reused only while their file stamps and contents match.
- A running MCP server also caches the host plugin tool surface. It retains global config
  and a read-only store handle, compares plugin rows, freshly loaded plugin data and file
  stamps for config, manifests and admission witnesses, plus definition paths and digests.
  Definition edits, read failures, wildcard additions/removals and literal-path repairs
  refresh admission on the next request, including plugins previously refused for invalid
  definitions. The server rebuilds only when those inputs change. Audit writes alone
  leave the surface reusable. The adapter replaces definitions, wire-name translation and
  tool-list caches together, so install, upgrade and host toggles reach the next request.
  Workspace toggles are applied to each list and enforced by workspace dispatch.

### 4.7 Dashboard

**Decision (2026-09-27):** Reverse the original read-only dashboard boundary for
enable and disable at host and workspace scope. Operators need to switch an
already installed plugin off or back on while viewing its state, and the runtime
already rebuilds the tool surface when those states change. Keep install,
remove, upgrade and grant decisions on the CLI: those actions introduce new
code or authority and need an explicit command review. Dashboard host re-enable
is limited to the recorded grant set and program paths; changed or absent
consent must be reviewed with `orbit plugin enable`.

The `plugins` tab lists every installed or pinned plugin from `GET /api/plugins` (enable
state, diagnostics, tools, panels, links). Its plugin records and CLI JSON from
`plugin list`, `show`, `add`, `enable`, `disable` and `upgrade` share one
`orbit-core` projection. Both include the consented `build` record, program
resolution/grant diagnostics, `tools[].agent_callable`, `panels[].refresh_ms` and
`pages[]` (id, title, tools, `actions[]` with `tool`, `consented` and `active`, kit
version, `state` and its `diagnostic`). `add` and `enable` also name each page, the tools
it may call and its actions in the text they show.
The HTTP profile also includes effective `enabled` and `host_orbit_version`,
and abbreviates `source` and `install_path` under the home directory to `~`;
CLI paths remain usable as filesystem arguments. Session `capabilities` are
added by the HTTP list handler rather than the plugin projection.

The tab draws each panel with one generic renderer:

| `render` | Input the panel's tool returns | Rendering |
|---|---|---|
| `kv` | an object | one label/value row per key in the plugin's JSON member order; nested values as compact JSON |
| `table` | an array of objects (or `{rows: [...]}`) | columns are the union of row keys, first-seen order across rows and each row's JSON member order |
| `markdown` | a string, or an object with a `markdown` or `text` string | the dashboard's `renderMarkdown` wrapper (raw HTML escaped, then DOMPurify) |
| `json` | anything | pretty-printed JSON |

Mismatched output falls back to `json`; `group` is a presentation hint. The API preserves
the JSON member order returned by the plugin, so `kv` labels and the `table` renderer's
first-seen column order reflect the plugin's exec reply. This presentation ordering does
not change persisted identity contracts: JSON values used in preparation fingerprints,
review digests and task-pilot replay identities are recursively key-sorted at the hashing boundary.
Typed definition hashes retain their existing struct field order.

- `GET /api/plugins/<ns>/panels/<id>` runs the panel source through the audited tool dispatch
  with no caller input, for any dashboard session. This is safe because a panel source must be
  a `read_only` tool: `validate_structure` refuses a manifest whose panel names a mutating tool,
  and the read re-checks the loaded manifest.
- `GET /api/plugins/<ns>/pages/<page>/` returns an active page as one HTML document under
  its frame policy, and `POST /api/plugins/<ns>/pages/<page>/call` runs one `read_only`
  tool the page declares, with schema-checked input, through the same audited dispatch.
  `GET /api/plugins/<ns>/pages/<page>/parts` returns the same page's markup, scripts,
  styles and kit version as JSON, from which another host's dashboard writes the document
  under its own policy [ORB-29538]. All sit behind the unchanged origin guard; the
  [plugin-pages design](../plugin-pages/2_design.md) §2–§3 and §5 hold the contract.
- A page's `actions` name mutating tools of its own plugin; `validate_structure` refuses
  any other name, a `read_only` tool there and a mutating tool under `tools`. An enabling
  CLI command records consent to each page's list in the host-owned grant witness (§4.1),
  and a dashboard host re-enable keeps the list last consented to, so an action a changed
  manifest added stays inactive until `orbit plugin enable` records it.
  `POST /api/plugins/<ns>/pages/<page>/actions/confirm` checks one action for an operator
  session and issues a one-time confirmation; `.../actions/run` spends it and runs the tool
  once with operator capability; `.../actions/cancel` releases one the operator did not
  use. Every run request that reaches audited dispatch, refused or run, has a
  `dashboard.operations` row (`plugin.page_action`) carrying the web session, the plugin
  and the page. It carries the tool only when the JSON request names a string `tool`; a
  request without one still gets its row. A request whose plugin or page id is invalid is
  refused before dispatch and writes no row.
- `POST /api/plugins/<ns>/enable` and `/disable` accept `{scope: "workspace"|"host"}`
  only from operator sessions; every attempt, including a denied one, is audited.
  Workspace writes change `[plugin_enablement]` in the served workspace;
  host writes change the host plugin row. A workspace enable under a disabled
  host is a structured `PluginDisabledOnHost` refusal.
- Host re-enable preserves the recorded grants and program paths. It refuses if
  the requested grant set differs from the recorded set, if freshly resolved
  program paths differ from the recorded paths, or if the witness is absent.
  The refusal names the grants or paths and the `orbit plugin enable` command
  for reviewing consent. Dashboard controls never expose `force`.
- The tab shows both states and an enable or disable control for each scope to
  operators only. Host disable asks for confirmation because all workspaces
  lose that plugin. Install, remove, upgrade and grant editing remain CLI actions.
- The server single-flights each workspace/plugin/panel and caches a success for `refresh_ms`
  (default 30 s; 1–3600 s). Failures are not cached. Serialized output is capped at 256 KiB
  (`PANEL_OUTPUT_LIMIT_BYTES`); a larger value becomes a bounded JSON prefix with
  `truncated: true` and a diagnostic naming size and limit.
- Dashboard runtimes compare host `plugins` rows (with `updated_at`) and the workspace's
  `[plugin_enablement]` toggles against those their tool surface was built from, and lazily
  rebuild on any change; no `orbit web serve` restart.
- `links` are tiles to plugin-hosted UIs with `{{config.<key>}}` rendered from the effective
  `[plugins.<ns>]`. A link containing `{{workspace}}`, `{{plugin_state}}` or an unknown config
  key is left wholly unrendered, never half-resolved. URLs must be `http://` or `https://`:
  `validate_structure` refuses other schemes and the renderer draws no tile for one.
- Plugins cannot add top-level destinations or toggle built-in features. `router.js` has one
  `plugins` entry, so new plugins need no frontend edits. A plugin may ship
  [pages](../plugin-pages/1_overview.md), sub-tabs under Plugins. Their manifest key,
  validation, bundle digest and listings [ORB-29534], serving [ORB-29536], drawing
  [ORB-29537] and actions [ORB-29539] are built.

### 4.8 Compatibility

- `requires.host_api` must equal the host's `PLUGIN_HOST_API` or be one supported major behind it.
  The supported majors begin at 1. A plugin one supported major behind still registers, and `doctor` prints a deprecation. Anything else refuses
  (`unmet_requirement` in `orbit-runtime/src/host/plugin/requirements.rs`).
- `requires.orbit` is checked on `enable` and again at runtime build; a mismatch after an
  upgrade flips the plugin Inactive with a diagnostic rather than failing the runtime.
- v1 `*.orbit-tool.yaml` sidecars and `orbit tool add` keep working;
  `orbit plugin migrate <binary>` writes a v2 manifest from a set of sidecars.

### 4.9 Fail closed, isolate blast radius

An invalid manifest, unresolvable `$ref`, schema rejecting its own `defaults`, missing binary
or collision refuses **that plugin** at load with one diagnostic; nothing else is touched. Tool
schemas compile at read time (naming the tool on failure) and may reference only themselves
(`#/…`); a separate schema file uses the manifest's `{ $ref: <path> }` form.

## 5. Conformance

`orbit plugin validate <dir>` — manifest schema, path containment, namespace collisions,
schema self-consistency, definition cross-references, and the `spec.web` rules of §4.7.
With `--render`, it previews the effective sandbox profile and child environment without
starting a backend or writing program links. Human and JSON output preserve environment names
and non-sensitive values while redacting credential values. Redaction applies only to this diagnostic
projection; backend calls receive their admitted environment values unchanged.

`orbit plugin test <dir>` — runs `spec.tests` goldens through the real protocol.

- Each file is `schemaVersion: 1`, `kind: PluginTest`, a list of
  `{name, tool, input, secrets, expect.output}` cases; `tool` is the manifest verb. A case naming an
  undeclared tool refuses the directory.
- `secrets: {<name>: <value>}` supplies fixture values for declared secrets, delivered exactly
  as stored ones are, each at version `fixture`; a declared secret the case omits is unset for
  that case. A fixture for an undeclared name refuses the directory. The run never reads the
  host's secret store, and refuses every `secret_updates` entry a backend returns.
- Configuration is manifest defaults plus an optional `--fixture-config <file>` JSON
  object of plugin keys, schema-validated before a backend starts. Strings from the fixture
  file substitute `{{workspace}}` and `{{plugin_root}}` before merging; manifest defaults
  pass through unchanged, matching installed calls. The same merged section feeds templates
  and backend context. Template expansion is single-pass, so markers inside a manifest
  default are not expanded recursively. Caller global/workspace `[plugins.<ns>]` values are
  never loaded for conformance, regardless of grants or workspace selection. There is no
  caller-config execution mode.
  Fixture-config runs do not certify the installed plugin's default suite.
- A temp directory stands in for the global root and workspace. This alone does not isolate
  absolute paths in configuration, explicit permissions or passed environment credentials.
  Use disposable sentinel state and model stubs when exercising external paths. Template paths,
  `network: loopback` and `orbit_tools` run under the requested profile. `sandbox: none`, an
  `fs.write` root that resolves outside the temp directory, `network: any`, or any `env_pass`
  is refused (printing the requested grants) unless `--accept-requested` or a `--grant` list
  names each; that consent is for the run only. Write roots are judged as the sandbox will
  open them — rendered with manifest defaults plus explicit fixture overrides, relative roots joined to the
  plugin root, and physically resolved — so a `{{config.<key>}}` default or a `../` root naming
  a host directory needs consent like an absolute path. Consent never lifts the write-root
  admission refusals (§4.1).
- Output is compared as JSON (exact, key order irrelevant); a failure prints expected beside
  actual and exits non-zero.
- A case can use `expect.error.code` and optionally `expect.error.retryable` and
  `expect.error.detail`. Omitted optional fields are not compared; detail, when specified, is
  compared as exact JSON and accepts `{{workspace}}` and `{{plugin_root}}` templates in strings.
  An input the declared `input_schema` refuses is refused before the backend starts, with
  `invalid_input`, retryable false and no detail; only an `expect.error` of that code, with no
  `retryable: true` and no `detail`, matches it. Any other Orbit error fails an `expect.error`
  case.
- A passing run records "Certified for: 0.x" on the installed plugin (`orbit plugin show`) only
  when that namespace is installed at the **same manifest digest**; a different install drops
  the claim.

`orbit plugin scaffold <ns>` — in `<ns>/.orbit-plugin/`: a Python `exec` backend, one
`read_only` tool with schemas, one `kv` panel over it, one disabled auto-task, one skill stub,
and three passing goldens.

## 6. What opens up in the codebase

All landed. Extension points the standard opened: `PluginLoader` registers manifest tools with
`register_mcp(scope)` / `register_inactive` and the MCP surface advertises them;
`PluginBackend::{Exec,Mcp}` replaces the unsandboxed `ExternalTool` path for plugins; one
skipped `PluginGroup` `Commands` variant carries the derived clap tree; dynamic
`plugins.<ns>.<key>` config admission; three generic `GOVERNED_OPERATIONS` rows (§4.1);
`plugin.tool_call` in `DeterministicAction`, with the `ToolCaller` kind on `ToolContext` that
bounds a deterministic step's declared programs by the call-time grant (§4.3); a
provenance-aware disabled-plugin skip beside `RETIRED_ROUTINE_JOBS`;
`.orbit-managed-plugin-assets.json`; and one `plugins` dashboard group with a generic renderer.

## 7. Phases (each its own PR into agent-main)

1. **Manifest + lifecycle** over the existing tool path — landed [ORB-12735]. orbit-graph's own
   migration is pending in that repository.
2. **Grants, sandboxed execution, `mcp` backend** (§4.1–§4.3) — landed [ORB-12736].
3. **Definitions, skills, config** (§4.5) — landed [ORB-12737].
4. **Derived CLI, dashboard panels, `plugin test`/`scaffold`** (§4.6, §4.7, §5) — landed [ORB-12738].
5. **Provider plugins** — deferred: open `ProviderRegistry` and collapse the four provider
   vocabularies only when a second external provider exists.

The [host-side broker](./specs/agent-call-broker.md#8-rollout-and-follow-up-tasks)
and [install-time builds](./specs/install-time-build.md#6-implementation) shipped
after these four phases. Neither is pending phase-5 provider work.

## 8. Risks

- **Grant fatigue.** `--grant requested`/`all` for interactive use; explicit lists for scripts.
- **Schema-derived CLI ergonomics.** Nested inputs make poor flags; `cli:` overrides and
  `--input` cover the long tail. No full clap parity.
- **Catalog shadowing surprises.** A workspace file silently shadows a plugin definition of
  the same name; `orbit run show` printing the resolving layer is the mitigation.
- **`mcp` backend lifetime.** One child per caller context per runtime process, never reclaimed
  before the runtime ends, so an `orbit mcp serve` visiting many workspaces holds a child per
  workspace. Idle eviction is the first fix if that bites.
- **Compat table drift.** orbit-research's own Orbit allowlist should give way to
  `requires.orbit` plus the conformance run.

## Resolved questions (2026-09-20)

1. **Namespace.** `orbit.<ns>.*` is reserved for Orbit-originated plugins (§1); third parties
   get bare `<ns>.*`.
2. **Dashboard features.** No `web.features` in v1; panels and links only. Pages under
   Plugins were added later by the [plugin pages](../plugin-pages/1_overview.md) design.
3. **Install model.** Global install per host with a committed `.orbit/plugins.yaml` pin; no
   vendoring (§3).
4. **Claude Code mirror.** `plugin/` stays the first-party mirror synced from
   `crates/orbit-core/assets`; it is not generated from installed plugins.

## Task References

- [ORB-12735] — phase 1: built the `plugin.yaml` v2 manifest, the
  `orbit plugin` lifecycle, and plugin tools reaching MCP `tools/list`.
- [ORB-12736] — phase 2: built grant enforcement and the sandboxed exec
  backend with the versioned envelope.
- [ORB-12737] — phase 3: built plugin definitions, skills and
  `[plugins.<ns>]` config.
- [ORB-12738] — phase 4: built the schema-derived `orbit <ns> <verb>` CLI,
  dashboard plugin panels and links, and `orbit plugin test`/`scaffold`.
- [ORB-12777] — confined the `orbit_tools` sandbox to named paths.
- [ORB-12778] — stopped a plugin escalating its own grants by writing its
  grant record.
- [ORB-12785] — bound the grant witness to the install a tampered
  `plugins` row would run.
- [ORB-12789] — repaired the plugin callback gate's allowed-tools source.
- [ORB-12798] — closed a callback bypass through process-group/session
  changes: the host-issued descriptor carries identity across `setsid`, and
  a confined child that loses it is refused instead of treated as an ordinary
  caller.
- [ORB-12799] — closed missing `fs.write` tails below symlinks bypassing
  the protected-global-root check.
- [ORB-12801] — bound callback sessions to the caller's effective tool
  ceiling.
- [ORB-12820] — fixed the MCP plugin backend's session key and
  `tools/call` routing.
- [ORB-12872] — settled the plugin write-root materialization rule.
- [ORB-12876] — stopped plain CLI reads from a plugin child bypassing
  `permissions.orbit_tools`.
- [ORB-12879] — repaired the callback schema v2 bump's tests and v1
  leftovers.
- [ORB-13115] — added task and run identity to the plugin call context.
- [ORB-21384] — refused unsupported remote-host callbacks with a clear warning.
- [ORB-21432] — refused same-host workspace callbacks outside a confined
  backend's binding before runtime bootstrap or store access.
- [ORB-21453] — withdrew one activity with an unregistered tool while keeping
  unrelated jobs available.
- [ORB-21609] — corrected the plugin activity `orbit doctor` claim to match
  its configured-catalog-only scope.
- [ORB-21774] — closed `--host` and id-routed bypasses of the cross-host
  callback refusal.
- [ORB-25145] — admitted exact-file writes to workspace root files, including
  a final symlink whose checked target stays inside the worktree.
- [ORB-29534] — added `spec.web.pages`, its validation, the page bundle digest and the
  page listings.
- [ORB-25955] — denied plugin children read access to the broker's GitHub run-log cache (`state/github-run-logs/`).
- [ORB-29536] — served plugin pages and their read-only tool calls.
- [ORB-29537] — drew plugin pages as sub-tabs under Plugins.
- [ORB-29538] — added the page parts route and wrote another host's page from it.
- [ORB-40900] — bound a grant to a digest of every file in the plugin's folder.
- [ORB-43305] — documented the numbered `Plugins` help sections when more than ten groups exist.
- [ORB-29539] — added page actions behind consent and a dashboard-drawn confirmation.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
