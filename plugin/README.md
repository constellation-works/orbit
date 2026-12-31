# Orbit plugin

This folder is the Orbit plugin. It adds Orbit's workflow skills and MCP tools
to a compatible coding-agent client, so the agent can create and follow durable
tasks, search earlier task history, and track delivery beyond chat alone. In
Claude Code it also turns task and run IDs in assistant replies into dashboard
links. The manifests name the author as constellation-works, the license as
MIT, and the homepage as https://github.com/constellation-works/orbit. The
three manifests carry this copy's release version.

Skill files are instructions, not programs. This folder starts three programs:
the Claude Code session-start check, the Claude Code links module, and the MCP
server named `orbit`.

## What you get

Three skills live under `skills/`. The `orbit` skill creates, executes, and
reviews tasks, searches task history and friction records, and records
evidence. The `orbit-orchestrate` skill supervises a backlog: preparing and
promoting ready tasks, assigning crews, dispatching runs, and diagnosing
failed or stuck runs. The `orbit-setup` skill installs and maintains Orbit on
a machine and its repositories: first setup, providers, MCP registration, the
scheduler, upgrades, and troubleshooting.

One MCP server, named `orbit`, launches the bare `orbit mcp serve` surface:
tools for workspaces, tasks, artifacts, friction, search, and attention.
The client discovers the exact tool list on connect. Additional toolsets —
runs, workflows (dispatch), decisions, routines, and others — are advertised
only when the host configures them (`machine.mcp.role` or
`machine.mcp.toolsets`), and operator-only actions among them also require
`--operator`, which the plugin manifests never pass.

In Claude Code, a task ID or run ID in plain prose in an assistant reply
becomes a dashboard link: `/t/<id>` for a task, `/r/<id>` for a run. See the
[links module notes](hooks/mod/README.md). The `evals/` folder is a test suite
run by hand with `claude plugin eval`; mocks answer its MCP calls, so no real
Orbit server starts then. See the [eval suite notes](evals/README.md).

## What it needs

- A client that loads one manifest surface here: Claude Code
  (`.claude-plugin/plugin.json`, `hooks/hooks.json`, `.mcp.json`), Codex
  (`.codex-plugin/plugin.json`), or an Agent Plugins client (`plugin.json`,
  `mcp.json`).
- Node.js 18 or later on `PATH` so `npx` can start the MCP server. The setup
  skill covers npm installs on macOS and Linux (x64/arm64) and Windows in WSL2.
- `bash` for the session-start check, and `python3` when available to read the
  working directory from a piped session payload; without it, the script uses
  the current directory.
- The `orbit` command reachable at session start for the links module, which
  looks under `~/.orbit/bin` first. If it is missing or fails, the session
  still starts: run links use defaults and task IDs stay plain.
- An initialized Orbit workspace at or above the working directory for
  workspace-scoped calls. If none is found, the session-start check tells the
  user to run `orbit init` once per machine, then
  `orbit workspace init --name <name>` from the repository root. The plugin
  does not run those commands.
- Network access the first time the MCP server starts with an empty cache, to
  download the pinned `@orbit-tools/cli` package below and — in its
  postinstall, or in its shim's lazy fallback when lifecycle scripts were
  skipped — the signed native `orbit` binary from GitHub Releases (see
  Downloads and sends below).
- A dashboard at the configured origin for links to open. Default
  `http://localhost:7878`; the module reads `machine.web.public_url` if set.

## Programs it starts, and when

### Session-start check (Claude Code)

`hooks/hooks.json` registers a `SessionStart` hook running `bash` on
`hooks/check-workspace.sh` with a five-second timeout. The script walks up
from the project directory seeking an initialized `.orbit` folder. It prints
nothing when it finds one; when it finds none, it prints a short JSON message
into the local session — a user note plus context saying no workspace was
found and how to create one. It only inspects the filesystem: no `orbit`
binary call, no state change.

### Links module (Claude Code)

`hooks/hooks.json` also lists one module, `hooks/mod/register.ts`, which
imports the rewriting code from `hooks/mod/linkify.ts`. Its `session.start` handler runs two
read-only local commands in parallel, each with a two-second timeout:
`orbit host list --no-probe --json` (stored task prefixes) and
`orbit config get machine.web.public_url --scope global --json` (dashboard
address). Its `ui.render` handler for `AssistantMessage` rewrites each
rendered reply: a registered task ID (prefix plus number) and a run ID
beginning `jrun-` become Markdown dashboard links. IDs in code, existing
links, and URLs stay as written; only displayed text changes, never the
stored transcript. Reads happen once at session start, so a new session picks
up changes.

### MCP server `orbit` (all three manifest surfaces)

When the client connects its MCP tools, it starts `orbit` over stdio with
this launch line, identical in `mcp.json`, `.mcp.json`, and
`.codex-plugin/plugin.json`:

```text
npx -y @orbit-tools/cli@<version> mcp serve
```

The `-y` lets `npx` fetch without asking, and `<version>` is the release
version pinned in the manifests, not `latest`. On a cache miss `npx`
downloads that pinned `@orbit-tools/cli` package from the npm registry. The
package's postinstall then downloads the signed `orbit-checksums.txt`, its
`orbit-checksums.txt.sig` signature, and the native
`orbit-<target>.tar.gz` binary archive from
`https://github.com/constellation-works/orbit/releases/download/v<version>/`,
verifies the RSA-SHA256 signature on the checksums and the archive's
SHA-256, extracts the binary, and installs it inside the `npx`/npm cache.
If lifecycle scripts were skipped, the package's `orbit` shim performs the
same download lazily on first run. On retryable download failures the
installer falls back to the GitHub REST API at
`https://api.github.com/repos/constellation-works/orbit/releases/...`,
sending `GITHUB_TOKEN` or `GH_TOKEN` to `api.github.com` when either is set
in the environment. The manifest launch definitions themselves name no
download address and add neither `--operator` nor `--workspace`: this is the
bare `orbit mcp serve` launch the setup references describe as plain agent
authority, advertising only the default tools listed above unless the host
configures additional toolsets.

## What it reads and writes

The session-start check reads `CLAUDE_PROJECT_DIR` when set; otherwise the
`cwd` field of the JSON payload piped to its stdin (via `python3` when
present), else its own current directory. Walking up, it tests each `.orbit`
folder for `config.yaml` or `config.toml`, or both `resources` and `state`
folders. It skips global `~/.orbit`: machine state, not a workspace.

The links module reads the two results above — prefixes for local and remote
hosts stored on this machine, plus the global dashboard address — and keeps
them in memory for the session. The MCP server and skills read and change
Orbit records only through session tool calls; task search uses a local
SQLite FTS5 index, per the setup skill. The starting programs create no
tasks.

Writes are narrow. The check and module write no files and change no state.
Starting the plugin writes only through `npx`: the downloaded package goes to
your local `npx`/npm cache (this folder does not name that path), and the
package's postinstall — or its shim on first run when lifecycle scripts were
skipped — downloads the signed checksums and native binary from GitHub
Releases, verifies the signature and SHA-256, and installs the binary in
that cache.

## Downloads and sends

Downloads: on a cache miss, the pinned `@orbit-tools/cli` npm package,
followed by that package's postinstall (or first-run shim fallback)
downloading `orbit-checksums.txt`, `orbit-checksums.txt.sig`, and
`orbit-<target>.tar.gz` from
`https://github.com/constellation-works/orbit/releases/download/v<version>/`
— with a fallback to
`https://api.github.com/repos/constellation-works/orbit/releases/...` on
retryable failures, using `GITHUB_TOKEN`/`GH_TOKEN` if set — verifying the
RSA-SHA256 signature and the archive's SHA-256 before installing the binary
in the `npx`/npm cache. Task search and the hook programs download nothing.

Sends: the check sends nothing over a network; its only output is the local
JSON message when no workspace exists. The links module also makes no
network requests. It writes dashboard addresses into displayed replies —
`http://localhost:7878` by default, or the configured `machine.web.public_url`
origin, plus `/t/<id>` or `/r/<id>`. Opening a link later is a separate
browser request to that dashboard.

MCP messages travel over stdio between your client and the local `npx`
server process on the same machine; the manifests define no remote MCP
address. Manifests and hook code name no telemetry or analytics endpoint, and
hook and module code makes no network requests.

## Remove it

Disable or uninstall the plugin in your client (its own plugin remove or
uninstall command) so it stops loading skills, hooks, and MCP launches.
Delete this folder if you installed it by copying it. Then start a new
session, ending the running MCP server and future hook runs.

Removal leaves the `npx`/npm cache copy and `~/.orbit` and any repository
`.orbit` folder untouched — hooks only read the latter — unless you delete
those yourself as a separate Orbit cleanup.
