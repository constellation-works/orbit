# CLI option details: plugins, tools, MCP and dashboard

What an option does beyond its one line of help. Each entry names the subcommand, then the option. An option that is
not here has nothing to add to `orbit <command> --help`, which also lists the accepted values.

## Contents

- [`orbit mcp`](#orbit-mcp)
- [`orbit plugin`](#orbit-plugin)
- [`orbit tool`](#orbit-tool)
- [`orbit web`](#orbit-web)

## `orbit mcp`

- `init --federated`: Register the federated mux as a separate `orbit-federated` MCP server, launched by `orbit mcp
  serve --mode federated`.
- `listen [ADDR]`: Address to bind, written `IP:PORT` (default: loopback). Only a process with this server's user id
  can open a session. Browser HTTP requests are rejected before MCP dispatch.
- `listen --allow-non-loopback`: Allow a bind address other hosts can reach. A connection is still refused unless the
  peer's user id is this server's, so a remote TCP client is refused. Use an SSH tunnel as this user.
- `listen --role <ROLE>`: Serve only one role's toolsets, as `orbit mcp serve --role` takes it. Roles: `operator`,
  `manager`, `resident`, `agent` or `reader`. Replaces the `machine.mcp.role` host config for this listener.
- `listen --toolset <TOOLSETS>`: Advertise these toolsets beside the role's or the default surface. Takes the same
  values as `orbit mcp serve --toolset`, such as `experiments`, `analytics`, `decision-channel`, `notice`, or `all`.
  Replaces the `machine.mcp.toolsets` host config for this listener.
- `serve --mode <MODE>`: Run as a client to other Orbit servers instead of serving this machine.
- `serve --operator`: Serve the operator profile with operator authority for governed operations.

## `orbit plugin`

- `add <SOURCE>`: Plugin source holding `.orbit-plugin/`: directory, `git+<url>#<ref>`, archive or URL. The source is
  a directory, a `git+<url>#<ref>` reference, a local archive, or an `https://` archive URL.
- `add --digest <DIGEST>`: `sha256:<hex>` the archive at an `https://` source must hash to. Required for such a
  source; Orbit never installs a downloaded archive it has not been told the hash of.
- `add --grant <GRANTS>`: Complete permission grant set to record when enabling (repeatable). Comma-separated: fs,
  network, env_pass, orbit_tools, unsandboxed, agent_tools. Replaces any recorded set. Scope fs to particular roots
  with `fs=<root>[,<root>]`, as `orbit plugin enable --grant` documents.
- `add --allow-build`: Consent to build this source on this host. A `git+<url>#<full commit id>` source whose manifest
  declares `spec.build` is refused without it; the refusal prints the build plan to review. Consent covers this one
  command and never comes from a pin or config.
- `disable --scope <SCOPE>`: Enable state to write: `host` (default) or `workspace`. `host` (the default) disables the
  plugin on this machine for every workspace and unlinks its skills. `workspace` switches it off only in the selected
  workspace (`--workspace` or the current directory); the host row, other workspaces and the host-level skill links
  are untouched.
- `enable --grant <GRANTS>`: Permission grants to record, or `none`, `all` or `requested`. Set the complete grant set,
  including optional filesystem roots. Full rules: [flag details](cli-flag-details.md).
- `enable --follow <PROGRAM>`: Follow a declared program's PATH symlink when its target changes (repeatable, host
  scope).
- `enable --force`: Overwrite a seeded routine or auto-task edited after Orbit wrote it. Without this, a customised
  file is preserved with a warning.
- `enable --scope <SCOPE>`: Enable state to write: `host` (default) or `workspace`. `host` (the default) enables the
  plugin on this machine for every workspace. `workspace` only turns a host-enabled plugin back on in the selected
  workspace (`--workspace` or the current directory) and seeds its routines and auto-tasks there; it is refused while
  the host has the plugin disabled, and never records grants.
- `migrate --out-dir <OUT_DIR>`: Source directory to write the plugin into (default: print the manifest). Writes
  `.orbit-plugin/plugin.yaml` plus the copied backend.
- `remove --record-only`: Remove only this host's record of the plugin, leaving installed files in place. Clears a
  record whose install path this host refuses, without deleting the path it names.
- `scaffold --dir <DIR>`: Source directory to create; the plugin goes in its `.orbit-plugin/` (defaults to
  `./<namespace>`).
- `sync --grant <GRANTS>`: Complete permission grant set to enable pinned plugins whose manifests request grants.
  Repeatable and comma-separated.
- `test --first-party`: Treat the source as a verified first-party checkout. An `origin: orbit` manifest then runs as
  it would after a verified install.
- `test --grant <GRANTS>`: Grants to consent to for this run (comma-separated). Consent to grants for this test run.
  Full rules: [flag details](cli-flag-details.md).
- `test --accept-requested`: Run under the profile the manifest requests. That includes an unconfined backend, write
  roots outside the run's temp directory, `network: any`, and `env_pass`. Does not record a host grant.
- `test --fixture-config <FILE>`: JSON file of fixture plugin keys over manifest defaults. Caller `[plugins.<ns>]`
  settings are always excluded, even with --grant or --accept-requested. Strings support {{workspace}} and
  {{plugin_root}}. Does not record certification. There is no caller-config execution mode.
- `upgrade --digest <DIGEST>`: `sha256:<hex>` the archive at an `https://` source must hash to. Required for such a
  source: the replacement archive is a new download and needs its own pin.
- `upgrade --grant <GRANTS>`: Permission grants authorizing the new manifest (comma-separated). Complete permission
  grant set authorizing and enabling the new manifest (repeatable, comma-separated): fs, network, env_pass,
  orbit_tools, unsandboxed, agent_tools. Without it, widened requests disable the plugin and clear its grants. Scope
  fs to particular roots with `fs=<root>[,<root>]`. Full rules: [flag details](cli-flag-details.md).
- `upgrade --allow-build`: Consent to build this source on this host. A `git+<url>#<full commit id>` source whose
  manifest declares `spec.build` is refused without it, even when the commit and command are unchanged; the refusal
  prints the build plan to review. Consent covers this one command and never comes from a pin or config.
- `validate --first-party`: Treat the source as a verified first-party checkout. An `origin: orbit` manifest is then
  validated as it would be on install.
- `validate --render`: Print the effective sandbox profile and child environment without running the backend. Uses the
  registered workspace's config. Outside one, renders with host config; use `--workspace` for workspace config.

## `orbit tool`

- `list --role <ROLE>`: List only the tools an `orbit mcp serve --role <ROLE>` server advertises. Also reports the
  role's tool count and approximate token size. Roles: `operator`, `manager`, `resident`, `agent` or `reader`.
- `run --input <INPUT>`: JSON input for the tool (use --input-file to avoid shell escaping issues with rich content).
- `run --input-file <INPUT_FILE>`: Path to a JSON file to use as input (bypasses shell escaping; preferred for
  markdown or multi-line content).
- `run --fields <FIELDS>`: Comma-separated top-level fields to keep from object output. Select fields from tool
  output. Full rules: [flag details](cli-flag-details.md).
- `run --full`: Return the tool's full unfiltered JSON output. This still expands compact list and artifact.put
  output. Task writes still omit `comments` and `history`; request them with `--input
  '{"fields":["comments","history"]}'`.
- `run --host <HOST>`: Host that the workspace selector names, by host name or `machine_id`. The selector is the
  input's `workspace` field, or the global `--workspace` when the input has none. Use a registered host name or
  `machine_id` (see `orbit host list`). Orbit reads that host's live workspace list and delivers the call to the
  selector it lists.

## `orbit web`

- `connect <SSH_HOST>`: SSH destination — anything `ssh` accepts (`host`, `user@host`, or a `~/.ssh/config` alias).
- `connect --port <PORT>`: Local port for the tunnel. Defaults to 7878, falling back to an ephemeral port if 7878 is
  already in use.
- `connect --remote-port <REMOTE_PORT>`: Port the remote `orbit web serve` listens on (remote loopback).
- `connect --workspace <SELECTOR>`: Workspace hint for the remote dashboard's `orbit web serve --workspace`. An
  existing server keeps its hint. Accepts a registered name, logical ID (`ws_*`), or remote checkout path.
- `connect --global`: Deprecated; does nothing. Remote dashboards always serve every registered workspace. The flag is
  still forwarded when spawning a dashboard, for compatibility with older remote binaries.
- `connect --no-operator`: Spawn the remote dashboard without operator capability. Operations controls stay read-only.
  The default passes `--operator` because the SSH login is the operator act.
- `open --no-open`: Print the ticket URL instead of opening a browser. The URL enrols the first browser that opens it,
  within five minutes.
- `open --host <NAME>`: Write the URL for a trusted host name instead of this host's loopback. The name must be listed
  in machine.web.trusted_hosts.
- `open --bind <IP>`: Loopback IP the dashboard listens on: 127.0.0.1 or ::1. Use the same IP as the `--host` of
  `orbit web serve`.
- `open --reset`: Replace this host's press key first. Every browser enrolled on this host must enrol again.
- `serve --global`: Deprecated no-op: the dashboard always serves every registered workspace. Global mode is the only
  mode now. Kept for existing scripts and `orbit web connect --global`, which forwards it when spawning a remote
  dashboard for compatibility with older binaries.
- `serve --workspace <SELECTOR>`: Set the browser's workspace hint by name, `ws_*` ID or checkout path. An unmatched
  selector clears the hint. Omit to derive the hint from the current directory. A valid dashboard link or remembered
  choice takes precedence when the host owns multiple workspaces.
- `serve --operator`: Grant operator capability for the dashboard's governed controls. Covers Operations,
  decision answers and the owner's handoff approve/revoke/recover actions. This flag is the dashboard's only operator grant: the server's
  terminal and ORBIT_OPERATOR are ignored. `orbit web connect` passes it by default.
