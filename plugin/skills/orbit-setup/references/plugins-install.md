# Plugins: installing

## Contents

- [Two halves: the machine installs, the checkout pins](#two-halves-the-machine-installs-the-checkout-pins)
- [Install](#install)
- [Switching a plugin off in one workspace](#switching-a-plugin-off-in-one-workspace)
- [What enabling installs](#what-enabling-installs)
- [The `orbit <ns>` command group](#the-orbit-ns-command-group)
- [The dashboard's Plugins tab](#the-dashboards-plugins-tab)

A plugin is one directory holding a `plugin.yaml` (`schemaVersion: 2`,
`kind: Plugin`) declaring a namespace and its contributions. In a source that
directory is `.orbit-plugin/`, the plugin root: `orbit plugin add`,
`upgrade`, `sync`, `validate` and `test` resolve a checkout, `git+` clone or
archive to it, and only it is installed.

A source
whose only manifest is a top-level `plugin.yaml` is refused, naming the
expected `.orbit-plugin/plugin.yaml`. Installing adds `<ns>.<verb>` tools to
`orbit tool list`, runnable with `orbit tool run`, and advertises any tool
with an `mcp_scope` to MCP clients as `<ns>_<verb>`. A plugin may also
contribute activities, jobs, scheduled chores, skills and a config section:
see [What enabling installs](#what-enabling-installs).

Task tracking and agent execution need no plugin. Add one only when the user
asks for its capability.

## Two halves: the machine installs, the checkout pins

A plugin lives once per machine under `~/.orbit/plugins/<ns>/<version>/`.
Enable state, grants, install paths and manifest digests are host-local,
never copied into the repository. A workspace can switch a host-enabled
plugin off for itself (see [Switching a plugin off in one workspace](#switching-a-plugin-off-in-one-workspace)).
A checkout keeps only a pin file.

Like the rest of `.orbit/`, it is gitignored per-user
checkout state, not shared by committing or cloning; copy it to another
checkout deliberately:

```yaml
# .orbit/plugins.yaml — per-checkout, gitignored
schemaVersion: 1
plugins:
  - name: graph
    version: "^0.4.1"
    source: git+https://github.com/constellation-works/orbit-graph#v0.4.1
    enabled: true
```

Cloning brings neither pins nor plugins. Plugin trees are never vendored, so
`orbit plugin add` refuses a source inside the current repository. A plugin
root containing a symbolic link is refused, naming the entry (the copy would
place the target's bytes in the root). Links elsewhere in the source
repository are not walked and do not block an install.

## Install

```bash
orbit plugin scaffold demo               # start a new plugin from a working example
orbit plugin validate ./my-plugin --render  # inspect the manifest and effective backend profile
orbit plugin add ./my-plugin             # install for this machine (disabled)
orbit plugin upgrade my-plugin ./my-plugin  # explicit source; review permission changes
orbit plugin enable my-plugin            # put its tools on the surface
orbit plugin list                        # what is installed or pinned here
orbit plugin show my-plugin              # tools, panels, and requested versus granted
```

`orbit plugin list --format json` and `orbit plugin show my-plugin --format
json` are machine-readable. Their records, and add/enable/disable/upgrade
receipts, include `build`, `programs` (recorded paths, grants, resolution
problems), `tools[].agent_callable` and `panels[].refresh_ms`.

HTTP plugin records add
`enabled` and `host_orbit_version`, and abbreviate the home directory in
`source` and `install_path` to `~` (CLI paths stay literal). The HTTP list
also carries session-specific enable/disable `capabilities`.

Run `orbit plugin test` before `add`. It applies ordinary template paths
itself, but stops and prints the requested grants when the manifest asks for
an unconfined backend, an absolute write root, `network: any`, or `env_pass`.
See [Certifying a plugin](plugins-certify.md#certifying-a-plugin-for-this-orbit).

`add` also accepts `git+<url>#<ref>` and a `.tar.gz` archive. A
`git+<url>#<full commit id>` source whose manifest declares `spec.build`
builds at install and needs `--allow-build` (see
[Backends built from source](plugins-backends.md#backends-built-from-source)). `--enable`
installs and enables in one step.

The tool registry is built at command
start, so an enable applies from the next command; restart a long-lived
`orbit mcp serve` to pick it up.

`add --grant …` requires `--enable`. For an installed namespace, `plugin
upgrade <ns> <source>` requires an explicit, non-empty source (omitting it
refuses before fetching or installing) and prints old and new permission
requests. The recorded database source is informational: a plugin with
`orbit_tools` can rewrite it, and the host-owned grant witness does not bind
it.

Supply and check the intended source on every upgrade
rather than copying the recorded value.

If filesystem roots, network mode, environment names, Orbit-tool callbacks or
the sandbox widened, Orbit disables the plugin, clears its grants and prints
the `plugin enable --grant …` re-consent command. An unchanged or narrower
request keeps the state. `upgrade --grant …` is explicit re-consent and
enables the new manifest.

A grant covers every file in the installed plugin's folder:

- For a non-widening replacement, the new files carry consent only when the
  previous file record was granted. A legacy install with no file record
  carries consent only when its previous host state was enabled; a disabled
  legacy install stays ungranted. The upgrade reports code changes with both
  digests.
- To grant the current files in the CLI, run `orbit plugin enable <ns>`. To
  explicitly consent to the complete permission set and grant replacement
  files during an upgrade, pass the reviewed set with
  `orbit plugin upgrade <ns> <source> --grant ...`; that enables the new
  install.
- Files changed any other way make the plugin inactive, naming both digests.
  Find out who changed them first. Then run `orbit plugin enable <ns>` to
  grant them as they are, or reinstall from a trusted source with
  `orbit plugin add <source> --force`.
- A changed program outside the folder, such as one in `~/.cargo/bin`, does
  not stop the plugin. The `plugin-files` row of `orbit doctor` names it; run
  `orbit plugin enable <ns>` to record the new one.
- A plugin granted before Orbit recorded these digests keeps running, and
  `plugin-files` asks for `orbit plugin enable <ns>`. Without `--grant` that
  keeps the recorded permissions.

A plugin that writes in its own folder switches itself off. Its durable files
belong in `$ORBIT_PLUGIN_STATE`.

When the pin file names plugins this machine lacks (for example, one copied
from another checkout):

```bash
orbit plugin sync --dry-run              # what this machine is missing
orbit plugin sync                        # install it
orbit plugin sync --grant fs,network     # consent to requested grants while enabling
```

Sync also applies each pin's `enabled:` and reconciles an enabled plugin's
seeded definitions into the current workspace. `enabled: false` switches the
plugin off in this workspace only, never the host row, so syncing one
workspace never changes another.

`enabled: true` turns a workspace
toggle back on, but enables a host-disabled plugin only with permission
review: a pin whose manifest requests grants stays disabled unless this
invocation supplies the complete reviewed set with `--grant`. Pin content is
never consent.

## Switching a plugin off in one workspace

```bash
orbit plugin disable graph --scope workspace   # off here; other workspaces keep it
orbit plugin enable graph --scope workspace    # back on here
```

The host row is the ceiling; the workspace toggle only narrows it. It is
`[plugin_enablement] graph = false` in `<workspace>/.orbit/config.toml`;
an unset entry inherits the host state. Off, the plugin's tools, job and
activity catalog entries, seeded routines and auto-tasks, and dashboard
panels vanish in this workspace, and a call refuses with
`plugin_disabled_in_workspace`.

`enable --scope workspace` while the host
row is disabled refuses with `plugin_disabled_on_host` and changes nothing:
enable on the host first, with its `--grant` review. Skill links stay (they
are host-level). A running MCP server or dashboard picks the change up on its
next call. `[plugin_enablement]` is refused in the global `config.toml`.

## What enabling installs

Beyond tools, `orbit plugin enable <ns>` applies the rest of the manifest:

| Contribution | Where it lands |
|---|---|
| `spec.definitions.activities`, `.jobs` | A `plugin:<ns>` catalog layer. A same-named workspace file shadows the plugin's; a shipped default is never displaced. `orbit run show` names the layer that resolved each `job:` / `activity:` reference and what it shadowed. |
| `spec.definitions.routines`, `.auto_tasks` | Seeded as `.orbit/routines/<ns>-<name>.yaml` and `.orbit/auto_tasks/<ns>-<name>.yaml` with `enabled: false` and a `# provenance: plugin:<ns>@<version>` header. |
| `spec.skills` | Linked from the install directory into `~/.agents/skills` and `~/.claude/skills` as `<plugin-namespace>-<skill-directory>`; `plugin validate` reports the ID before install; disable removes only that plugin's links. |
| `spec.config` | The `[plugins.<ns>]` config section, validated by the plugin's JSON Schema. |

Seeded schedules stay inert until a human reviews one and sets
`enabled: true`. A plugin may not ship a schedule already on, and its
routines may target only its own jobs or shipped defaults. Tell the user
plainly when proposing a plugin: enabling it starts nothing.

An upgrade re-seeds a file still matching what the plugin wrote; a file
edited since is kept, with a warning, until `orbit plugin enable <ns>
--force` takes the plugin's version. Disabling or removing the plugin (host
or `--scope workspace`) leaves the files in place and skips them.

`orbit routine list`, `orbit auto-task list`, MCP `orbit.auto_task` action `list`
(opt-in `--toolset automation` in the operator profile) and the dashboard
hide them; `--all` (MCP `include_inactive_plugins`, dashboard "Show hidden")
lists them inactive with a reason naming the plugin, and `show <name>` still
resolves them. Re-enabling restores them without re-seeding. Tasks minted
from a plugin auto-task carry `plugin:<ns>`.

Configure as usual: `orbit config set plugins.<ns>.<key> <value>` accepts
only declared keys, and `orbit config show` prints the value with
workspace/global provenance. A value the plugin's schema rejects refuses
*that plugin* at load, naming the key.

## The `orbit <ns>` command group

An enabled plugin gets a command group: `orbit <ns> <verb>` is built at
startup from each tool's `input_schema` and is the same audited operation as
`orbit tool run <ns>.<verb>` (same dispatch, dry-run and audit row). Flags
come from the schema's top level only:

| Property shape | Flag |
|---|---|
| `string` | `--kebab-case <VALUE>`; a schema `enum` is offered as the allowed values |
| `integer` / `number` | `--kebab-case <N>` |
| `boolean` | `--kebab-case`, or `--kebab-case=false` to set it explicitly |
| `array` of `string`, `integer` or `number` | `--kebab-case <VALUE>`, repeated |
| `object`, any other `array` (objects, booleans, untyped items), or untyped | `--kebab-case-json '<JSON>'` (so `flags: {type: array, items: {type: boolean}}` uses `--flags-json '[true,false]'`) |
| named in the manifest's `cli.positional` | a positional argument, in that order, alongside its `--kebab-case` flag; a JSON-shaped property keeps only `--<name>-json`, no positional form |

`--input '<json>'`, `--input-file` and `--dry-run` are always accepted;
`--input` overrides every flag and is the escape hatch for shapes no flag
expresses. A property whose flag would collide with an Orbit-owned one is
reachable only through `--input`. `--explain` prints the equivalent
`orbit tool run <ns>.<verb> --input '<json>'` without running the backend.

A boolean's explicit value needs `=`: `--kebab-case value` never takes
`value` as the flag's, so a boolean flag can precede a positional argument.

Only an enabled, loading plugin has a group. `orbit <ns>` for a disabled one
is an unknown command, not a silent no-op. `orbit --help` lists the machine's
groups under one `Plugins:` heading; with more than ten groups, the heading
numbers its sections, `Plugins 1:`, `Plugins 2:` and so on, each holding up to
ten. A plugin switched off in the current workspace keeps its group, and a call
refuses with `plugin_disabled_in_workspace`.

## The dashboard's Plugins tab

`orbit web serve` has a Plugins tab listing this host's plugins, each one's
state and diagnostic, and its declared panels. The **Installed** view shows
the plugin cards. A panel is one `read_only` tool's JSON drawn by a generic
renderer: `kv` (label/value rows), `table` (array of objects), `markdown`
(sanitised) or `json`.

Plugins can also declare local pages. For an active plugin, each page
appears as a tab beside **Installed**, also opened by its tile on the
Installed card. It loads from the installed bundle in an iframe sandbox that
allows scripts but not same-origin access. Pages are separate from panels
(which render tool data) and from link tiles (which open plugin-hosted UIs
at `http://` or `https://` addresses).

Panels run no plugin JavaScript. `orbit plugin validate` refuses a panel over
a *mutating* tool, naming it. Dashboard host **Enable** uses matching consent
already recorded by the CLI; it cannot grant replacement files and refuses
when their consent is missing or stale. Use `orbit plugin enable <ns>` in the
CLI to grant the current files, adding the complete `--grant` set when the
permission request also needs re-consent. Install, upgrade and consent changes
stay on the CLI.

The web server caches and single-flights panel reads for 30 seconds by
default, so several tabs cause one audited backend call per window. A panel
may set `refresh_ms` between 1000 and 3600000 in `spec.web.panels[]`; failed
reads are retried, not cached. Serialized output above 256 KiB returns a
bounded prefix with a truncation diagnostic. CLI lifecycle changes show on
the next dashboard request without restarting `orbit web serve`.
