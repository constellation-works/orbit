---
title: Guides
description: "One guide per job: deliver work, use the dashboard and other interfaces, improve results, run several machines, maintain state, and extend Orbit."
---

This page lists every guide, grouped by the job it helps you do. New to Orbit? Start with the
[Quickstart](/getting-started/). Your agent can do most of these for you with
the bundled `orbit-setup` and `orbit-orchestrate` skills.

## Deliver

<ul class="orbit-index">
  <li><a href="/how-to/continuous-delivery/"><span class="orbit-index-title">Run a delivery window</span><span class="orbit-index-desc">Prepare the backlog, drain it for a set time, retune or stop the drain, and clean up worktrees.</span></a></li>
  <li><a href="/how-to/recover-delivery/"><span class="orbit-index-title">Recover a failed delivery</span><span class="orbit-index-desc">Find why a delivery failed, retry or requeue blocked tasks, and repair cancelled pull requests.</span></a></li>
  <li><a href="/how-to/standing-drain/"><span class="orbit-index-title">Keep a drain running</span><span class="orbit-index-desc">Enable the standing-drain keeper, pause or resume drain intent, and clear an open crash breaker.</span></a></li>
  <li><a href="/how-to/recurring-work/"><span class="orbit-index-title">Schedule recurring work</span><span class="orbit-index-desc">Install the scheduler clock, turn on routines, and define auto-tasks that file chores.</span></a></li>
  <li><a href="/how-to/attention/"><span class="orbit-index-title">Find what needs attention</span><span class="orbit-index-desc">List what waits on you across workspaces and hosts.</span></a></li>
  <li><a href="/how-to/decision-channels/"><span class="orbit-index-title">Decision channels</span><span class="orbit-index-desc">Have held work ask you for a decision, and answer it.</span></a></li>
  <li><a href="/how-to/fleet-notices/"><span class="orbit-index-title">Fleet notices</span><span class="orbit-index-desc">Tell agents and operators about a temporary condition, then retire the notice.</span></a></li>
  <li><a href="/how-to/run-a-resident/"><span class="orbit-index-title">Run a resident</span><span class="orbit-index-desc">Start a resident, enable its cycle routine, pause or stop it, and read its digest and metrics.</span></a></li>
</ul>

## Interfaces

<ul class="orbit-index">
  <li><a href="/how-to/mcp-integration/"><span class="orbit-index-title">Connect your agent</span><span class="orbit-index-desc">Connect Claude Code, Codex, Cursor and other agent clients over MCP, and choose each session's tools.</span></a></li>
  <li><a href="/how-to/dashboard/"><span class="orbit-index-title">Dashboard</span><span class="orbit-index-desc">Approve and ship tasks, follow runs, run a drain and read analytics in a browser.</span></a></li>
  <li><a href="/how-to/claude-code/"><span class="orbit-index-title">Claude Code mod</span><span class="orbit-index-desc">Open tasks and runs from assistant replies.</span></a></li>
  <li><a href="/how-to/desktop/"><span class="orbit-index-title">Desktop app</span><span class="orbit-index-desc">Run the dashboard in a native window with a tray and notifications.</span></a></li>
  <li><a href="/how-to/mcp-apps/"><span class="orbit-index-title">MCP Apps control center</span><span class="orbit-index-desc">Open the control center, a task or a run from an MCP client.</span></a></li>
</ul>

## Improve

<ul class="orbit-index">
  <li><a href="/how-to/experiments/"><span class="orbit-index-title">Run an experiment</span><span class="orbit-index-desc">Split real tasks between agent treatments and read the result.</span></a></li>
  <li><a href="/how-to/friction/"><span class="orbit-index-title">Report and triage friction</span><span class="orbit-index-desc">Record what made work harder than it should have been, then triage it.</span></a></li>
</ul>

## Multiple machines

<ul class="orbit-index">
  <li><a href="/how-to/multi-host/"><span class="orbit-index-title">Run Orbit across hosts</span><span class="orbit-index-desc">Register SSH hosts, route tasks by prefix and select remote workspaces.</span></a></li>
  <li><a href="/how-to/distributed-drain/"><span class="orbit-index-title">Set up a distributed drain</span><span class="orbit-index-desc">Let a second machine pull work from the one that owns the backlog.</span></a></li>
</ul>

## Maintain

<ul class="orbit-index">
  <li><a href="/how-to/diagnostics/"><span class="orbit-index-title">Investigate failures</span><span class="orbit-index-desc">Trace a failure through doctor, run output, host logs and audit events.</span></a></li>
  <li><a href="/how-to/state-and-backup/"><span class="orbit-index-title">Back up and move state</span><span class="orbit-index-desc">Back up the databases, verify a restore, and move tasks between machines.</span></a></li>
  <li><a href="/how-to/task-publication/"><span class="orbit-index-title">Publish and restore tasks</span><span class="orbit-index-desc">Snapshot task records to a Git repository you control, and restore them.</span></a></li>
  <li><a href="/how-to/workspace-maintenance/"><span class="orbit-index-title">Maintain workspaces</span><span class="orbit-index-desc">Sync shipped defaults, apply migrations, rename or rebind workspaces and remove them.</span></a></li>
  <li><a href="/how-to/github-authentication/"><span class="orbit-index-title">Authenticate with a GitHub App</span><span class="orbit-index-desc">Run Orbit's GitHub calls as a GitHub App installation, grant its permissions and check access with doctor.</span></a></li>
</ul>

## Extend

<ul class="orbit-index">
  <li><a href="/how-to/write-activity/"><span class="orbit-index-title">Write an activity</span><span class="orbit-index-desc">Define your own agent or deterministic step in YAML.</span></a></li>
  <li><a href="/how-to/plugins/"><span class="orbit-index-title">Install and grant plugins</span><span class="orbit-index-desc">Add a plugin, grant only the permissions it needs, and enable it per workspace.</span></a></li>
</ul>
