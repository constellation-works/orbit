---
title: Privacy
description: "What Orbit, its MCP server, its agent plugins, and orbit-cli.com do with your data."
reader: "anyone deciding whether to use Orbit or this website"
question: "what do Orbit, its MCP server, its plugins and this website do with my data?"
tableOfContents:
  minHeadingLevel: 2
  maxHeadingLevel: 2
---

<a id="summary"></a>

Orbit runs on your machine. We run no service that receives your data. The CLI,
MCP server, and plugins send no telemetry, analytics, usage statistics, or crash
reports to us or to anyone else.

Your data leaves your machine only through tools you configure and commands you
run, such as your AI coding agent, your Git host, and npm. Each handles that data
under its own terms.

**Effective date: 15 November 2026**

This policy covers the Orbit project maintained by
[constellation-works](https://github.com/constellation-works):

- the `orbit` command-line tool, installed from GitHub Releases, `install.sh`,
  or the `@orbit-tools/cli` npm package;
- the Orbit MCP server (`orbit mcp serve` and `orbit mcp listen`);
- the Orbit plugins for Claude Code, Codex, and Cursor; and
- this website, `orbit-cli.com`.

## Data Orbit stores on your machine

Orbit keeps its state in local files and local SQLite databases:

- **Global root** (`~/.orbit` by default; override it with `--root` or
  `ORBIT_ROOT`; Orbit-managed child runs may use `ORBIT_REGISTRY_ROOT`):
  configuration, the workspace registry, task records, the audit log, run
  history, and registered hosts in `hosts.toml`. The JSONL tracing feed is
  the exception: an ordinary invocation always writes it to
  `~/.orbit/state/logs/orbit.jsonl`, even when `--root` or `ORBIT_ROOT`
  selects other data, and `orbit log tail` reads that same path by default.
  Only an Orbit-managed child run diverts the feed under its managed
  registry root (`ORBIT_REGISTRY_ROOT`), or under an explicit `--root` or
  `ORBIT_ROOT` when that names a different root; the host registry itself
  stays where the host configured it.
- **Repository root** (`.orbit/` in each workspace): workspace configuration,
  resources, runtime state, the local search index, and agent worktrees.

That state includes task titles, descriptions, and comments; audit events; agent
invocation records, such as token counts and cost estimates; and the output of
agent runs. It stays on your disk and is never uploaded to us. Orbit redacts
values that look like credentials before it writes logs, audit records, and
captured agent error output.

Orbit does not store API keys for AI providers. Agent processes start with an
empty environment, and Orbit adds only the variables your configuration allows.

## When data leaves your machine

Orbit makes an outbound connection only because you configured a tool or ran a
command. These are the destinations.

### AI coding agents you choose

Orbit runs agent work by launching the CLI of the provider you configure: Claude
Code, Codex, Gemini CLI, Antigravity, Grok, GitHub Copilot, or Muse Code (the
Cursor, Pi, and OpenCode lanes were [retired](/concepts/agents/#retired-providers)).
It passes the agent your task's context, such as the task
description, prompts, and workspace files. The agent may send that content to
its provider, under the provider's own terms and privacy policy. Orbit itself
does not contact any AI provider's API.

### Your Git host

Delivery workflows run `git push` and `git fetch` against your repository's
remotes. They use the GitHub CLI (`gh`) to open, update, and merge pull requests
and to read code-scanning and Dependabot alerts. These requests go to the Git
host you configured, under that host's terms.

Scheduled routines that contact GitHub or perform delivery are shipped
disabled until you enable them. When selected by the seeding policy, the local
`worktree-gc` and `task-pilot` routines seed enabled. The local `host-health`
auto-task seeds disabled, like the other shipped auto-tasks. Unattended
scheduled runs require the host's Orbit scheduler clock to be enabled.

### Task publication (optional)

`orbit task publication publish` pushes a snapshot of your task records to a
separate Git repository that you bind to the workspace. It runs only when you
run it. Orbit refuses remote URLs that contain credentials. Attachments are
published only if you pass `--attachments include`, and even then files such as
`.env`, `*.pem`, `*.key`, and `credentials.json` are rejected.

### Installing and updating Orbit

- **npm.** Installing `@orbit-tools/cli`, including when a plugin runs it with
  `npx`, downloads the package from the npm registry. Its install script then
  downloads the matching Orbit binary, checksum, and signature from GitHub
  Releases and verifies them. These requests send only a fixed
  `@orbit-tools/cli installer` User-Agent. `ORBIT_SKIP_DOWNLOAD=1` or
  `ORBIT_BINARY` skips the download.
- **`install.sh`** downloads release files from GitHub Releases, or from
  `ORBIT_INSTALL_BASE_URL` if you set it.
- **`orbit update`** asks the GitHub Releases API for the latest version and
  downloads it, sending an `orbit-cli/<version>` User-Agent. You can run it
  yourself; when enabled, the host-health auto-task can also run `orbit update --check`
  on its schedule.
  `ORBIT_UPDATE_RELEASE_DIR` points it at a local mirror instead.

GitHub and npm receive the usual request metadata, such as your IP address,
under their own terms.

### Other commands you run

- `orbit plugin add` with an `https://` or `git+` source downloads that source
  with `curl` or `git`.
- `orbit web connect`, remote MCP destinations, and the hosts you register
  with `orbit host add` connect over SSH to hosts you name. `orbit host add`,
  `orbit host list`, `orbit host show` and `orbit doctor` open an SSH session
  to each registered host to read its identity, version and workspaces.
  `orbit host list --no-probe` reads the stored registry locally.
- `orbit workspace readiness`, run on a replica, opens an SSH session only to the
  replica's selected owner, for its `owner-host` row. `orbit doctor`'s `hosts` row
  probes every registered host; the readiness report probes only the owner. Its
  other rows read local state only.
  - Separately, it runs a read-only admission preflight with the replica's
    owner: it first asks whether the owner admits this replica. The owner's
    probes use separate SSH sessions.
  - It sends a second probe to exchange protocol fingerprints only if the
    first call succeeds and its reply has a compatible protocol schema and
    fingerprint.
  - A compatible first reply may report an admission refusal; that refusal
    does not decide the verdict or stop the second probe. An error from either
    call or an incompatible reply stops the preflight and is reported.
  - The verdict uses the owner identity and admission result in the second
    successful, compatible reply.

## Local servers

- `orbit mcp serve`, the MCP server the plugins start, talks to your agent
  client over standard input and output. It opens no network port.
- `orbit mcp listen` binds `127.0.0.1:7879` by default and refuses any other
  interface unless you pass `--allow-non-loopback`. It accepts a connection
  only when the peer's user id is the server's, and refuses a different user
  or a remote TCP client before reading any message.
- `orbit web serve` (the dashboard) binds `127.0.0.1:7878` and refuses
  addresses that are not loopback. A Tailscale Serve name you list in
  `machine.web.trusted_hosts` is admitted only with a Tailscale login you list
  in `machine.web.trusted_logins`. Its content security policy lets pages load
  scripts, styles, and other resources only from the dashboard itself.

## Agent plugins

The Claude Code, Codex, and Cursor plugins contain skills (Markdown
instructions) and an MCP configuration. The Claude Code plugin also has a
session-start hook and a mod that links task and run IDs in assistant replies.

- The MCP configuration starts `npx -y @orbit-tools/cli@<version> mcp serve`
  locally. [Installing and updating Orbit](#installing-and-updating-orbit)
  covers the npm download.
- The session-start hook checks whether your project or working directory is
  inside an `.orbit/` workspace. If it is not, the hook shows a fixed message.
  It makes no network calls.
- The mod reads the stored host registry and dashboard address locally once
  at session start. It changes only the displayed reply. Opening a link
  sends the task or run ID to the dashboard.

The MCP server gives your agent access to your local Orbit tasks and tools. What
the agent then does with that content is governed by its provider; see
[AI coding agents you choose](#ai-coding-agents-you-choose).

## This website

`orbit-cli.com` is a static site hosted on Cloudflare Pages.

- It has no analytics, tracking pixels, advertising, or third-party scripts, and
  loads no fonts or other assets from other domains.
- The site's code sets no cookies. Light mode is the default and writes nothing
  to browser storage. If you use the theme toggle, your light or dark choice is
  stored in local storage as `orbit-theme-choice` and never leaves your
  browser. An earlier version stored a `starlight-theme` value automatically;
  the site now ignores it.
- Site search runs in your browser against an index served from this site. Your
  search queries are not sent anywhere.
- Cloudflare, as the host, processes the standard data of each request, such as
  IP address, user agent, and requested URL, to serve and protect the site,
  under [Cloudflare's privacy policy](https://www.cloudflare.com/privacypolicy/).
  Cloudflare may set strictly necessary security cookies.
- Links to GitHub and other sites are governed by those sites' policies.

## Children

Orbit is a developer tool and is not directed at children.

## Changes to this policy

When this policy changes, we update the effective date at the top of this page.
The page's history in the
[Orbit repository](https://github.com/constellation-works/orbit/commits/main/website/src/content/docs/privacy.md)
records every revision.

## Contact

Send privacy questions to the Orbit maintainers:

- Private reports and sensitive questions:
  [open a private advisory](https://github.com/constellation-works/orbit/security/advisories/new)
  (the contact listed in [`security.txt`](/.well-known/security.txt)).
- General questions: [GitHub issues](https://github.com/constellation-works/orbit/issues).
