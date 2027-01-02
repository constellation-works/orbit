# Plugins: permissions, grants and secrets

## Contents

- [Permissions and grants](#permissions-and-grants)
- [Secrets](#secrets)

## Permissions and grants

The manifest's `spec.permissions` block is a **request**, never a grant.
`--grant` on an enabling add, enable, upgrade or sync is the only authority;
`orbit plugin show` prints requested and granted side by side. Record only
grants the user authorizes.

| Grant | What the manifest asks for | What granting it does |
|---|---|---|
| `fs` | `permissions.fs.read` / `.write` / `.write_files` | Opens exactly those paths to the sandboxed backend; `write_files` only the named existing files, never their parent directory (see below). |
| `network` | `permissions.network: loopback\|any` | Network access; without it, TCP is refused. |
| `env_pass` | `permissions.env_pass` | Copies those variables from Orbit's environment into the child. `ORBIT_*` names are reserved for Orbit's envelope: `validate_structure` refuses a manifest naming one, and the privilege-bearing ones (`ORBIT_OPERATOR`, `ORBIT_WORKSPACE_CLAIM_TOKEN`) never reach the child regardless. |
| `orbit_tools` | `permissions.orbit_tools` | Lets the backend call those Orbit tools back through `orbit tool run`, and nothing else. |
| `unsandboxed` | `backend.sandbox: none` | Runs the backend unconfined. The broker refuses calls from agents in a sandboxed run. |

`permissions.fs.write_files` requests writes to exact existing files, such as a runtime file
named by `{{config.<key>}}`, without opening their directory:

```yaml
permissions:
  fs:
    write_files: ["{{config.runtime_file}}"]
```

Each entry must render to the absolute physical path of an existing regular file the
current user owns, with one hard link and no other-write bit (except a `{{workspace}}` link
to such a file, below). A group write bit is accepted (umask 0002 checkouts work), as is a
group-writable parent directory the user owns. Spell paths physically: on macOS,
`/private/tmp/...`, not the `/tmp` alias.

Missing files, directories, and paths through a symbolic link or an unsafe directory are
refused.

To rewrite one file at the workspace root, such as `AGENTS.md`, grant it by template:

```yaml
permissions:
  fs:
    write_files: ["{{workspace}}/AGENTS.md"]
```

`{{workspace}}` renders to the calling workspace (for an agent in a managed run, the
task's worktree). The file may be a symbolic link inside the workspace whose target is a
regular file in the same workspace, outside `.git` and `.orbit` (for example `AGENTS.md`
-> `CLAUDE.md`); the sandbox grants the target, so writes go through and the link stays.

Write the
file in place (truncate and write); replacing by rename needs a directory grant. The grant
never reaches `.git/`, `.orbit/`, another root file, or a file outside the workspace; a link
whose target is outside the workspace, missing, or in `.git` or `.orbit` is refused.
Without a workspace, a symbolic link is always refused. `orbit plugin test` creates each
such file, empty, in its scratch workspace before the cases run.

Outside `orbit plugin test`, Orbit never creates such a
file or widens its grant: creating or replacing by rename needs a `fs.write` directory grant. A scoped `fs=<root>` grant
covers a `write_files` entry only when it names that file or an ancestor directory.
Adding an entry, or changing where a config value resolves, needs consent again. Linux
binds the existing inode; macOS uses a file-rooted `subpath` rule; neither grants
siblings.

Admission refuses `write` or `write_files` paths containing `*` or `?` in any
component, given or behind a link: macOS reads them as wildcards. Each entry names one
exact path. On Linux, exact-path and subtree read exclusions stay effective for
later-created paths. Wildcard exclusions cover only matches present when rules are
compiled; later matches may be readable, and that limitation is logged at spawn. This
read restriction is separate from wildcard refusal for `write` and `write_files`.

A `read` or `write` folder may be reached through a symbolic link that the operator made
where the plugin cannot write. Every link on the way is judged, also one behind such a
link. List the folder by the path that really holds it.

A start is refused for any link below the workspace or the plugin's state in a `write`
entry; for a link that lies in a folder the plugin may write (its state or a listed write
folder; for a `write` entry also the workspace) and leads out of it or to nothing; and for
a path through more than 40 links.

A plugin requesting an ungranted grant registers its tools **inactive**: a call is
refused with a diagnostic naming the grant and the fixing `orbit plugin enable --grant …`.
Granting is per host, never synced.

Backends run confined: Landlock (from the granted paths) on Linux, `sandbox-exec` on
macOS. A write outside the granted profile fails, as does TCP without the `network` grant.
A `sandbox: none` plugin needs `unsandboxed` and `orbit plugin doctor` reports it while
enabled.

Callbacks are the only way back into Orbit. The backend gets its per-call session record
on file descriptor 3, inherited by descendants; `ORBIT_PLUGIN` and `ORBIT_ALLOWED_TOOLS`
inform the child but are not the gate. `orbit tool run` and MCP tools/call verify the
descriptor against the host-owned record and refuse anything beyond its effective tool
ceiling.

The host runs a sandboxed backend's calls over file descriptor 4. A call with either
descriptor closed is refused; changing environment variables or `setsid` cannot expand
access.

A sandboxed plugin backend cannot call `orbit.pipeline.wait` or a tool owned by another
plugin through its host. The host refuses either callback as a policy denial. To verify,
run the callback from the plugin and check the call result for that refusal.

The retired environment token and process
ancestry never authorize callbacks. Keep descriptors 3 and 4 open in the backend and in
any child that calls `orbit`.

A notice post is a callback with a second gate: who posts. Listing
`orbit.notice.post` under `permissions.orbit_tools` lets the backend reach
that tool through `orbit tool run`, and the broker forwards a managed
notice write — but neither creates a poster. `resolve_notice_poster`
derives the poster from the caller's resolved capabilities and its run
binding, never from tool input.

It accepts only an attributed operator, an orchestrator session naming a
configured crew, or a managed agent run with a validated worker binding or
host-attested activity binding. Anything else is refused
`notice_poster_unidentified` (`PosterUnidentified`).

A deterministic `plugin.tool_call` step with no managed task has none of
these bindings, so granting the callback cannot give it a notice identity;
a run-stamped `orbit tool run` alone is refused the same way. No manifest
permission changes this: do not add an identity, permission, or
cross-workspace grant to work around it.

Retain the event for a run that can post it. Return the finding as
structured plugin output (title, body, evidence references), and post from
a managed escalation task that owns a worker binding: that run calls
`orbit.notice.post` after checking the open notices, preferring a
`linked_task` (the fix task) or citing evidence. Re-posting the same
subject corroborates the open notice instead of opening a duplicate.

This matches `resolve_notice_poster` (who may post) with `may_post_scope`
and `may_post_kind` (what that poster may post). An ordinary managed agent
may post only `workspace` scope and only `incident` or `info` kinds; a
resident cycle may also post `warn`, and `maintenance` is never an agent
kind. Its notice needs a `linked_task` or evidence, defaults to and is
capped at 24 hours, holds at most 2 open notices per task, and posts at
most 5 times per task per day.

A `read_only` plugin tool is callable by an identified agent, operator or runner.
A `mutating` tool requires operator or runner capability unless its manifest
sets `agent_callable: true` and the operator has granted `agent_tools`:

```yaml
- name: capture
  execution_kind: mutating
  agent_callable: true
  mcp_scope: workspace
```

Declare it only for append-only or proposal-only tools whose writes suit an agent session.
Default false; true on a read-only tool is invalid. Review the backend before granting:
Orbit checks consent, not whether the implementation is append-only.

`orbit plugin enable <ns> --grant agent_tools` consents to the declared verbs at that
manifest digest. List every other needed grant too, or `--grant requested` after
reviewing. Without consent the plugin stays inactive. Enable output names these tools and
the grant's status; `plugin list` names them; `plugin show` shows their declarations and
requested versus granted.

Another agent-callable verb on
upgrade widens permissions and needs fresh consent, even with `agent_tools` granted. Older
Orbit hosts reject the field and grant.

A consented tool is callable over `orbit mcp serve` without `--operator`, through
`orbit tool run` and its derived CLI command, with the caller audited. The declaration
grants no operator authority, filesystem access or callback permission. Activity
allowlists and denials still apply; `required_tools` and allowlist membership grant no
capability. Unmarked mutations still require operator/runner.

`ORBIT_OPERATOR=1` and `--operator` keep their existing behavior for your own calls. They
do not reach a backend: when it calls an Orbit tool, that call is an agent's, even when you
started the host from your terminal. A task update it sends cannot force a status, discard a
candidate, answer a pilot hold or attach evidence as the operator.

An installed plugin is code the user chose to run; say so when proposing one. The sandbox
bounds what a backend reaches, not what it does within those bounds.

## Secrets

A plugin for an authenticated service declares its credentials by name in the manifest;
the user sets values on this machine. Never put a credential in `[plugins.<ns>]` config or
ask for one in a prompt.

```yaml
spec:
  secrets:
    - name: refresh_token          # lowercase letter, then a-z 0-9 _ - (max 64)
      description: OAuth refresh token.
      rotatable: true              # the backend may replace it
```

```bash
orbit plugin secret set <ns> refresh_token < token.txt   # or run it in a terminal to be prompted
orbit plugin secret list <ns>                            # names, set/unset, updated-at — never values
orbit plugin secret rm <ns> refresh_token
```

- The value comes from stdin or a non-echoing prompt. A value on the command line is
  refused: argv is visible to other processes and lands in shell history. Only names the
  installed manifest declares can be set.
- On Unix, values live in `~/.orbit/state/plugin-secrets/<ns>.json` (mode `0600`), unreadable
  by every plugin backend, its own file included; Orbit reads and hands them over. A value
  never appears in CLI output, `plugin show`, the dashboard, logs or audit rows. On Windows
  `secret set` is refused, because Orbit cannot yet restrict the file to its owner there.
- Each call carries the plugin's own set declared secrets in the request: `exec` reads
  `context.secrets` on stdin, `mcp` `params._meta.orbit.secrets` on tools/call. Each entry
  is `{"value": …, "version": …}`; `version` is opaque and changes on every write. An unset
  secret is absent, so handle that (`secrets` is present exactly when the manifest declares
  secrets).

  Values are read per call, so a `secret set` reaches a running `mcp` server's next call.
  Nothing goes into the backend's environment or argv, no grant is needed, and a plugin
  never receives another's secrets. The audit row records delivered names, never values.
- `orbit plugin enable` names every unset declared secret, and `orbit plugin doctor` keeps
  reporting them. `upgrade` keeps secrets the new manifest still declares; `remove`
  deletes them unless `--record-only` is passed.
- These are operator commands: a plugin backend calling them is refused `policy_denied`.
- A backend rotates a `rotatable: true` secret by answering with `secret_updates`, beside
  `ok`/`output` on `exec` stdout or as `result._meta.orbit.secret_updates` on an `mcp`
  result:
  `{"<name>": {"value": "<new>", "expected_version": "<version it was delivered>"}}`
  (`null` writes only while unset). Orbit applies it by compare-and-swap, so of two calls
  rotating from one version exactly one wins.

  An undeclared or non-rotatable name, malformed entry or stale version is refused with a
  warning naming the secret, never a value, and the call still returns its output (or
  error). Updates apply even when the call reports `ok: false`, so a token refreshed before
  a failed request is kept. The next call's `secrets` shows what is stored; the audit row
  records each name as `applied` or `refused`. `orbit plugin test` refuses every update.

  OAuth refresh with X, which invalidates the old refresh token on every refresh:

  ```json
  {"ok": true, "output": {"posted": "…"},
   "secret_updates": {"refresh_token": {"value": "<new refresh token>",
                                        "expected_version": "<context.secrets.refresh_token.version>"}}}
  ```
