---
title: Use the Claude Code mod
description: "Open Orbit tasks and runs from links in Claude Code replies."
reader: "a Claude Code user who wants links to Orbit tasks and runs in replies"
question: "how do I install the Orbit mod for Claude Code and point its links at my dashboard?"
---

Install the Orbit plugin in Claude Code to turn [task](/concepts/tasks/) and
[run](/concepts/activities-jobs/) IDs in assistant replies into links to the
[dashboard](/how-to/dashboard/). IDs in code, URLs and existing links stay as
written.

## Set up

1. Install the plugin in Claude Code.

   ```text
   /plugin marketplace add constellation-works/orbit
   /plugin install orbit
   ```

2. [Install and initialize Orbit](/getting-started/install/).
3. Open a new Claude Code session. The plugin reads the local
   [host registry](/how-to/multi-host/) and dashboard address once at startup.

<a id="dashboard-address"></a>

## Set the dashboard address

Links use `http://localhost:7878` by default. Start the local dashboard with
`orbit web serve`. If you use a remote dashboard, a different port or a tunnel
on another port,
[set the public dashboard address](/how-to/dashboard/access/#set-the-public-dashboard-address).
Start a new Claude Code session after changing the address or registering a host.

Task links open the task on the host that owns its prefix. A run link opens a
run on the machine serving the dashboard. If the host registry is unavailable,
assistant replies still link run IDs.

## Upgrading from the task band and panes

Use the dashboard or Orbit's [MCP tools](/how-to/mcp-integration/) to review
tasks, follow runs and take actions. The former band, status line, toasts, Board
and Ship panes, prompt cards, automatic commit trailers and slash commands have
been removed. The mod has no plugin settings.
