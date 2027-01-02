<p align="center">
  <a href="https://orbit-cli.com">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/assets/orbit-lockup-on-dark.svg" />
      <img src="docs/assets/orbit-lockup-on-light.svg" alt="Orbit" width="340" />
    </picture>
  </a>
</p>

<h3 align="center">Agents write. Orbit delivers.</h3>

<p align="center">
  <a href="https://github.com/constellation-works/orbit/releases"><img src="https://img.shields.io/github/v/release/constellation-works/orbit" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/@orbit-tools/cli"><img src="https://img.shields.io/npm/v/@orbit-tools/cli" alt="npm" /></a>
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT" /></a>
  <a href="https://orbit-cli.com"><img src="https://img.shields.io/badge/docs-orbit--cli.com-informational" alt="Docs" /></a>
</p>

Orbit is a local-first runtime for coding agents. Keep using your authenticated agent CLI; Orbit adds a durable task queue, sandboxed worktrees, file locks for parallel runs, a gated delivery pipeline, and an audit log.

Orbit is pre-1.0. It runs on macOS and Linux (x64 and arm64), and on Windows only through [WSL2](docs/runbooks/RB-23-windows-wsl2.md), not yet verified on a Windows host.

<p align="center">
  <img src="docs/assets/orbit-demo.gif" alt="Animated tour of Orbit's dashboard and delivery workflow." width="880" />
</p>

**Why:** fast agents make planning, review, and traceability easy to lose. Orbit keeps the prompt, plan, and review behind every change, with a task ID on every workflow commit.

- **Single binary, no cloud.** State lives in `~/.orbit` and `.orbit/`; Orbit sends no telemetry.
- **Bring your own agents.** Use the provider CLIs you already have authenticated, without giving Orbit API keys.
- **MIT licensed.** No paid tier or hosted offering.

## How it works

```text
You:    The fsProfile lookup is undocumented. Get that fixed.
Agent:  Files a proposed task with acceptance criteria. Approve it and ship?
You:    Yes.
Agent:  Queues it, then runs plan → execute → review in a locked, isolated worktree.
        Opens a pull request. Review and merge it, then approve the task to close it.
```

Nothing starts without approval; PR runs stop for your review unless you authorize `--complete`. The task record keeps the prompt, plan, execution trace, and review. For larger specs, ask your agent to orchestrate: the bundled `orbit-orchestrate` skill splits the work, queues it once approved, runs it in parallel, and diagnoses failures ([delivery workflows](https://orbit-cli.com/getting-started/workflows/)).

## Quick start

**You need:** Node 18+, an authenticated agent CLI, and authenticated `gh` for pull requests.

```bash
npm install -g @orbit-tools/cli
orbit init    # machine name, task-ID prefix, agent skills, and Linux sandbox setup
```

Open your agent in the repo and ask it to **“set up Orbit for this repo”**. The bundled `orbit-setup` skill registers it, connects MCP, runs `orbit doctor`, and asks for choices such as the PR target branch. Start a fresh agent session, then ask: **“Add a hello.txt file containing hello; file it as an Orbit task.”** Approve and ship the task when prompted, review and merge the PR, then approve the task to close it. To watch it run, [open the dashboard](#open-the-dashboard).

Prefer a plugin? [Install Orbit for Claude Code, Codex, or Cursor](https://orbit-cli.com/getting-started/install/#install-as-an-agent-plugin). Every MCP tool has a CLI twin; for the same loop without an agent, see [your first task from the terminal](https://orbit-cli.com/getting-started/first-task/#from-the-terminal).

<details>
<summary>Set up the repo by hand</summary>

```bash
cd <repo> && orbit workspace init --mcp    # add --ship-mode local to skip PRs
orbit doctor
```

Review each checkout file listed by `workspace init` before committing. In particular, `orbit workspace init --mcp` writes `.mcp.json` with `--operator --workspace <ws_id>`: this grants operator authority and binds a machine-local workspace ID. Do not commit that entry into a shared repository. A new `orbit mcp init` entry without `--operator` is agent-only; existing operator entries persist until removed. Review generated client config before sharing it. Local delivery refuses tracked changes, merge conflicts, and untracked paths overlapping incoming changes.

`orbit doctor` checks CLI presence for the configured default crew and enabled complexity-pool crews, which also serve system work, and warns when no MCP client is registered; it does not check provider sign-in or MCP connectivity. Use `orbit doctor providers` for all executor definitions. See [Linux sandbox readiness and distro coverage](docs/runbooks/RB-11-linux-sandbox.md).

</details>

| To… | Run |
|---|---|
| Inspect a task or run | `orbit task show <ID>` · `orbit run show <RUN_ID>` |
| Open the dashboard in a desktop window | Build the app in [`desktop/`](desktop/README.md) |
| Pick the default crew (provider and model) | `orbit config set workflow.default_crew <crew>` |
| Route tasks to crews by complexity | `orbit config set --global workflow.hard_complexity_crews '["opus"]'` ([automatic crew pools by complexity](docs/config/06-crews.md#automatic-crew-pools-by-complexity)) |
| Upgrade | `npm install -g @orbit-tools/cli@latest` (`orbit update --check` shows what's new) |

## Open the dashboard

```bash
orbit web serve --operator
```

Your browser opens `http://127.0.0.1:7878` with every workspace on this machine, and that browser can make changes for eight hours. Keep the terminal open; Ctrl-C stops the dashboard.

| You want to… | Do this |
|---|---|
| Read, approve, ship and cancel, but not change settings or run automations | Leave out `--operator` |
| Keep making changes after eight hours | `orbit web open` |
| Make changes from a different browser | `orbit web open --no-open`, then paste the link there |
| Open another machine's dashboard | `orbit web connect <ssh-host>` |

The [dashboard guide](https://orbit-cli.com/how-to/dashboard/) covers its views, phone access and troubleshooting.

## Learn more

- **[orbit-cli.com](https://orbit-cli.com):** guides, concepts, and the full CLI and config reference
- **[Plan and govern](https://orbit-cli.com/concepts/#plan-and-govern):** durable tasks, audit records, friction, and local search
- **[Execute safely in parallel](https://orbit-cli.com/concepts/#execute-safely-in-parallel):** sandboxes, locks, gated pipelines, and the supported agent CLIs
- **[Run unattended](https://orbit-cli.com/concepts/#run-unattended):** bounded drains, optional completion, recurring reviews, and multiple machines
- **[Observe and extend](https://orbit-cli.com/concepts/#observe-and-extend):** dashboard, plugins, and bundled agent skills
- **[Docs start page](docs/README.md):** three doors by reader and a map from each subject to its pages
- **[Configuration reference](docs/config/README.md):** crews, pools, base branch, sandbox
- **[Crews and complexity pools](docs/config/06-crews.md#automatic-crew-pools-by-complexity):** how Orbit picks a provider, model and effort level for a task with no explicit crew
- **[Connect your agent](https://orbit-cli.com/how-to/mcp-integration/#connect):** operator and agent-only authority over MCP
- **[Federated MCP](https://orbit-cli.com/how-to/mcp-integration/#register-the-federated-mux):** one MCP connection across several machines
- **[Scoping rules](https://orbit-cli.com/reference/scoping/#where-state-lives):** where machine and workspace state lives
- **[Runbooks](docs/INDEX.md#runbooks):** backups, recovery, and upgrades
- **[Positioning](docs/principles/01-positioning.md):** what Orbit is for, and what it deliberately isn't
- **[Optimistic merging](docs/principles/03-optimistic-merging.md):** the preferred delivery mode: merge fast, review after landing, keep the queue draining
- **[ARCHITECTURE.md](ARCHITECTURE.md)** and **[design docs](docs/INDEX.md#designs):** how the crates fit together, and why
- **[CHANGELOG.md](CHANGELOG.md):** release notes; breaking changes ship in minor releases

## Contributing

Pull requests are welcome, from typo fixes to new executors. Small fixes can go straight to a PR; bigger changes start with an issue. See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE.md)
