# Orbit User Guide

Orbit runs coding agents in your own environment. A task records what you want and how to check it. A run uses your configured agent to make the change in a separate Git worktree. You can follow the run, review its pull request, and find the decisions behind it later.

This guide follows [Orbit v0.63.0](https://github.com/constellation-works/orbit/releases/tag/v0.63.0). Check your installation with `orbit --version`. For the options in your build, append `--help` to any command.

[Install](#installation) · [Set up a repository](#first-time-setup-human-walkthrough) · [Ship your first task](#the-task-lifecycle) · [Diagnose a wait](#sandboxing--parallel-execution) · [Find a command](#common-command-cheat-sheet)

## Why Orbit Exists

A chat can end before a change ships. Orbit keeps the request, acceptance criteria, execution summary and review together so the next person can see what was agreed and what actually ran.

## Core Concepts

- A **workspace** connects a repository to its backlog and delivery settings.
- A **task** describes the desired outcome. A **run** records one attempt to deliver it. One task can have several runs.
- A **crew** selects a provider, model and effort level for the work.
- A **decision request** records a question that holds work for an operator. Find open questions with `orbit decision list`.
- The **audit log** records events that help you trace a run. A **friction report** captures a recurring problem for follow-up.

## Installation

For the npm installation, use Node.js 18 or newer on macOS or Linux (x64 or arm64). On Windows, use a Linux environment under WSL2. Native Windows is unsupported. Sign in to an agent CLI. For GitHub pull requests, install and authenticate GitHub CLI (`gh`) and use a repository with a GitHub remote.

```bash
npm install -g @orbit-tools/cli
orbit --version
orbit init
```

Run `orbit init` once per machine. Choose a machine name and task ID prefix, then follow the prompts for agent skills and Linux sandbox setup where applicable.

For npm upgrades, check with `orbit update --check` and install with `npm install -g @orbit-tools/cli@latest`. Then run `orbit migrate --confirm` in each workspace and `orbit workspace sync --all` once on each host.

### Agent plugin (limited surface)

The [Claude Code, Codex and Cursor plugins](https://orbit-cli.com/getting-started/install/#install-as-an-agent-plugin) give one agent Orbit tools and skills through a pinned CLI. Install the CLI on your PATH for the dashboard and setup across agents.

## First-Time Setup (Human Walkthrough)

Open your agent in the repository and ask it to “set up Orbit for this repo.” The `orbit-setup` skill walks you through registration, MCP integration and the PR target branch. For manual setup, run these commands at the repository root.

```bash
orbit workspace init --mcp
orbit workspace show
orbit doctor
orbit doctor providers
```

- The default delivery mode opens pull requests. To use local delivery instead, pass `--ship-mode local` to `orbit workspace init` during setup.
- Review and commit the checkout files listed by initialization, including any MCP client files, before shipping. Start a fresh agent session to pick up the tools.
- `orbit doctor` checks the workspace and configured CLI availability. Verify provider sign-in separately and ask your agent to list Orbit tasks to check the MCP connection. The [MCP guide](https://orbit-cli.com/how-to/mcp-integration/) explains permissions.

## The Task Lifecycle

Try this in a repository where adding a small file is fine. Use a PR workspace and keep the same shell open for these steps. If you prefer the dashboard, ask your agent to file the task below, then choose **Approve** and **Ship** in **Tasks**.

Tasks can also be `blocked` while waiting for a dependency or decision, deferred to `someday`, declined as `rejected`, or `archived`. Inspect a task’s history to see why it moved.

### 1. Propose a change

```bash
TASK_ID=$(orbit task add --workspace . \
  --title "Create orbit-hello.txt" --complexity low \
  --context file:orbit-hello.txt --allow-missing-context \
  --acceptance-criteria "orbit-hello.txt exists at the repository root." \
  --acceptance-criteria "Its only line reads hello from orbit.")
orbit task show "$TASK_ID"
orbit task lint "$TASK_ID"
```

The task starts in `proposed`. A title and complexity are required. The context tells Orbit which paths the task expects to change. Here `--allow-missing-context` lets you name a file before it exists.

### 2. Approve and ship

Check the criteria and address any lint findings first. Check for overlapping work before shipping a named task, since explicit selection can override a lock wait.

```bash
orbit task update "$TASK_ID" --approve
orbit task locks list
```

Approval moves the proposal to `backlog`. If no other run has already picked it up and the path is clear, start delivery.

```bash
orbit run ship "$TASK_ID"
```

The command prints a run ID and returns while the work continues. Follow the run with `orbit run show RUN_ID`, replacing `RUN_ID` with that ID. Orbit moves the task through `in-progress` to `review` on a successful default PR run.

### 3. Review, merge and close

Read the execution summary with `orbit task show "$TASK_ID"`. Review the diff, checks and any reviewer verdict on the PR. Once you have merged it on GitHub, ask Orbit to verify the merge and close the task.

```bash
orbit task settle-merged "$TASK_ID"
orbit task show "$TASK_ID"
```

Settlement only checks an existing merge. An eligible task moves to `done`. Delivery windows also check recently merged PRs. If a task stays open, check the reported reason for a live run or claim, incomplete handoff evidence, or outstanding post-deploy criteria.

## Shipping Work: `orbit run ship`

Choose one delivery path for the work.

| Goal | Command | What happens |
|---|---|---|
| Ship one approved task | `orbit run ship "$TASK_ID"` | Selects the named task explicitly. |
| Ship the ready backlog | `orbit run ship` | Selects eligible work automatically. |
| Keep up to two tasks running for a window | `orbit run auto --for 30m --concurrency 2` | Admits ready tasks for 30 minutes. Active runs can finish afterward. |
| Deliver locally | `orbit run ship "$TASK_ID" --mode local` | Commits and merges into the base branch locally. Start with a clean checkout. |

**Merge authority.** Default PR delivery stops at review. Only add `--complete` when you want that run to merge eligible PRs and close the tasks after verification. Branch protections still apply. On a drain this covers the entire window, including tasks admitted later. It never approves proposals. See [delivery workflows](https://orbit-cli.com/getting-started/workflows/).

## Sandboxing & Parallel Execution

A worktree separates edits. Context locks help the scheduler avoid overlapping work. On Linux, use `orbit doctor providers` to check executor sandbox readiness.

**Why is a task waiting?** Start with `orbit run readiness`. For a path conflict, use `orbit task locks list` to identify the holder and `orbit task locks contention` to see which backlog tasks overlap. A task with no context holds no context lock.

A drain can wait for a lock. Naming a task in `orbit run ship` can override that wait, a future start time, missing context or unassessed complexity. Orbit records overridden checks in task history. Other holds, such as an active task pilot, still apply. Check `orbit run show RUN_ID` for tasks that did not start and the reason for each.

## The Web Dashboard

Run `orbit web serve`. It opens [the local dashboard](http://127.0.0.1:7878/) in a browser and lets that browser make changes for eight hours. After that, or for another browser on the same machine, run `orbit web open`. Open **Tasks** to inspect the backlog, approve work or follow a run with **View run**. For a failed run, inspect the failed step and its error before resuming. See the [dashboard guide](https://orbit-cli.com/how-to/dashboard/).

## Operational Friction

Report a recurring problem with its impact and the agent family involved. This example uses Codex. Replace `FRICTION_ID` with the returned ID when the problem is fixed.

```bash
orbit friction add --model codex \
  --body "Tool discovery took 30 seconds on every fresh session, delaying the first task."
orbit friction stats
```

After verifying the fix, run `orbit friction resolve FRICTION_ID`.

## Where State Lives

| Default location | Contents |
|---|---|
| `~/.orbit/tasks/workspaces/` | Task bundles grouped by workspace |
| `~/.orbit/orbit.db` | Machine database for audit events, runs, routines and friction records |
| `~/.orbit/` | Workspace registry, machine configuration, skills and shared resources |
| `<repo>/.orbit/` | Workspace identity, local configuration, resources, routines and auto-tasks |
| `<repo>/.orbit/state/` | Worktrees, logs, run files and local search index |

Keep both roots when moving or backing up Orbit. Deleting the checkout’s `.orbit/` can discard local configuration and active worktrees even though task bundles live elsewhere. See [state and scope](https://orbit-cli.com/reference/scoping/) and [backup instructions](https://orbit-cli.com/how-to/state-and-backup/).

## Common Command Cheat Sheet

Replace `RUN_ID` with the ID printed by the ship command or shown in run history.

| Question | Command |
|---|---|
| What needs my attention? | `orbit attention` |
| Which tasks are queued or under review? | `orbit task list --status backlog,in-progress,review` |
| Has someone worked on this before? | `orbit search "rate limiting"` |
| Which runs started recently? | `orbit run history --limit 20` |
| Where did a run stop? | `orbit run show RUN_ID` |
| What did the process print? | `orbit run logs RUN_ID` |
| Which events belong to this run? | `orbit run events RUN_ID` or `orbit run trace RUN_ID` |
| What happened in the past hour? | `orbit audit list --since 1h --limit 50` |
| How did implementers perform? | `orbit agents scorecard --role implementers` |
| How do I compare other roles? | `orbit agents scorecard --role reviewers` or `orbit agents scorecard --role pilots` |

## Getting Help Inside Your Agent

After MCP setup, try asking “Find earlier Orbit tasks about rate limiting and summarize the decisions.” For larger changes, the `orbit-orchestrate` skill can break a specification into proposals for review. The tools available to a session depend on its permissions.

## Command Groups

Run `orbit --help` for the command groups in your installed version. Use `orbit task --help` or `orbit run --help` to narrow the list. Use `orbit ps` to inspect long-running Orbit processes on this machine.

## Current Status

Orbit is pre-1.0. The [CLI reference](https://orbit-cli.com/reference/cli/) covers commands and flags. Check the [release notes](https://github.com/constellation-works/orbit/releases) before upgrading across minor versions.
