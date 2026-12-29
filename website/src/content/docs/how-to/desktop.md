---
title: Use the desktop app
description: "Install the Orbit desktop app, use its tray menu and notifications, and fix a dashboard that does not start."
reader: "an operator running the Orbit dashboard in a desktop window"
question: "how do I install and use the Orbit desktop app, and fix a dashboard that does not start?"
---

Install the Orbit desktop app to run the [dashboard](/how-to/dashboard/) in a
native window with a tray menu and notifications. It starts `orbit web serve`
for you in the background, and notifies you when a [task](/concepts/tasks/)
needs review or a [run](/concepts/activities-jobs/) fails on any of your
[hosts](/how-to/multi-host/).

The [MCP Apps control center](/how-to/mcp-apps/) runs inside an MCP client.
The [Claude Code mod](/how-to/claude-code/) adds dashboard links to assistant
replies.

## Install

The app does not bundle Orbit. It runs the `orbit` CLI installed on your
machine.

1. Install and initialize the CLI:

   ```bash
   npm install -g @orbit-tools/cli
   orbit init
   ```

2. Download the app from the
   [GitHub releases](https://github.com/constellation-works/orbit/releases) page.

| Platform | Packages |
|---|---|
| Linux | `.deb` and `.AppImage`, for x64 and arm64. |
| macOS | Attached only to releases built with Apple signing credentials. |
| Windows | None. Orbit runs inside WSL2. |

## Start the app

The window opens on a status page, *Starting the Orbit dashboard…*, while the
app starts `orbit web serve` on `127.0.0.1`. When the server is listening, the
window loads the dashboard.

The app always starts its own server. It never attaches to one that is already
running. External links, such as documentation or pull requests, open in your
default browser.

## Close or quit

| Platform | Closing the window |
|---|---|
| macOS | Hides the window. The menu bar icon stays, and polling and notifications continue. To stop the server and exit, choose **Quit Orbit** or press `⌘Q`. |
| Linux | Quits the app and stops the server. |

## Tray menu

The icon sits in the system tray on Linux and the menu bar on macOS.

| Menu item | Action |
|---|---|
| Status line | `Dashboard server not running`, `Dashboard server not responding`, or the [drain](/how-to/continuous-delivery/) and 24-hour failure counts, for example `2 drains running · 1 failure in 24 h`. |
| Attention items | Up to 8 failed runs (`Failed: <title>`) and 8 review tasks (`Review: <title>`). Clicking one opens the dashboard at that run or task. |
| **Open Orbit** | Restores and focuses the window. |
| **Restart Dashboard Server** | Stops the server and starts a fresh one. |
| **Check for Updates…** / **Install Orbit X.Y.Z…** | Checks GitHub releases. When an update is ready, the item offers to install it. |
| **Launch at Login** | Toggles starting Orbit when you log in. |
| **Quit Orbit** | Stops the server and exits. |

A count that could not be read shows `Drains unavailable` or `failures unavailable`.

## Updates

The dashboard comes from your `orbit` CLI. After `orbit update`, the server
switches to the new version and the window follows by itself.

The app updates only its own window and tray. It checks GitHub releases one
minute after launch and every 24 hours.
**Check for Updates…** checks at once.

- The app verifies the release's signed checksum manifest against the Orbit
  release public keys built into it. It rejects a manifest that fails, and
  discards a download whose hash does not match.
- When a verified update is ready, you get a notification and the menu item
  becomes **Install Orbit X.Y.Z…**.
- Choosing it opens a confirmation dialog. Nothing is downloaded or applied
  until you confirm.
- On macOS and with an AppImage, the app replaces itself and restarts. If it
  cannot, it opens the verified disk image, or saves the AppImage to Downloads.
- With a `.deb`, it saves the verified package to Downloads and shows the
  `sudo apt install` command.

## Notifications

Every 20 seconds the app checks this host and every registered remote host for
active drains, runs that failed in the last 24 hours and tasks in review.

- It also notifies you when a drain finishes, when a drain is held, and when
  a task waits for a red base branch to pass.
- One failed task produces one notification and one tray entry, however many
  runs failed under it. More than three new items of one kind in a single
  check arrive as one summary notification that opens the newest.
- With more than one host registered, a notification names the host and
  workspace. Tray rows show the title only.
- A host that stops responding and comes back does not re-announce its old
  events.
- Clicking a notification or its tray row opens the dashboard at that run
  (`#runs?run_id=<id>`) or task (`#tasks?open=<id>`).

## If the dashboard does not start

The status page shows the error, what to do about it and a **Retry** button.
The usual cause is that the app cannot find `orbit`. It looks in this order:

1. the directory in `ORBIT_INSTALL_DIR`
2. `~/.orbit/bin`
3. your `PATH`
4. `~/.cargo/bin`, `~/.local/bin`, `~/.npm-global/bin`, and the `bin` directory
   of each Node version under `~/.nvm/versions/node`
5. `/opt/homebrew/bin`, `/usr/local/bin` and `/usr/bin`

If `orbit` lives elsewhere, set `ORBIT_BIN` to the executable's path. It
overrides the search:

```bash
export ORBIT_BIN="/custom/path/to/orbit"
```

Then click **Retry**, or choose **Restart Dashboard Server** from the tray.

If the server fails to bind or exits during startup, read
`dashboard-server.log`:

| Platform | Log directory |
|---|---|
| Linux | `~/.local/share/works.constellation.orbit.desktop/logs/` |
| macOS | `~/Library/Logs/works.constellation.orbit.desktop/` |

The file is readable only by you. It is truncated when the server starts, once
it is larger than 8 MiB.
