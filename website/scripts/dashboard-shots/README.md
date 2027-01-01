# Dashboard screenshots

The dashboard images in `website/src/assets/dashboard/` are captured from a
running dashboard by `capture.mjs`. It only reads: it opens views and one
run's detail. It never presses Approve, Ship, Start, or any other action.

Regenerate them after a release that changes the dashboard, with the dashboard
running (`orbit web serve`, or `orbit web connect <host>`). All six published
images use synthetic data, so they show no live task titles, user names, or
host names:

```bash
npm --prefix .orbit/tmp/orbit-playwright install --no-save playwright
NODE_PATH="$PWD/.orbit/tmp/orbit-playwright/node_modules" \
  node website/scripts/dashboard-shots/capture.mjs \
  "http://localhost:7878/?workspace=ws_demo" website/src/assets/dashboard --fixture-core
```

`--fixture-core` intercepts every dashboard API read, so the selected
workspace can be `ws_demo` even when the local server has no such workspace,
and the host file the pages show is an isolated demo registry. `local-demo` is
local; six remote examples use `.invalid` targets and are intentionally
unreachable. Seven hosts exercise Fleet's compact Hosts view, where unreachable
rows sort before the local host, and show its Hosts, Workspaces, Drains and
Remote access tabs.
The page clock is pinned to 2026-10-08 07:26:47 PDT, so relative times and the
refresh clock come out the same on every capture. For the Drain shot only, the
fixture holds admissions on a CPU throttle, so the Tasks dock shows its throttle
note; the other captures keep an unthrottled host.

The published run-detail image is a synthetic successful
`task_pr_pipeline` sample. For a live run-detail capture, the script replaces
identifier-shaped task, friction and run labels in the capture DOM before
taking the screenshot; the server's records are unchanged. Pick a successful
`task_pr_pipeline` run and capture it by id:

```bash
NODE_PATH="$PWD/.orbit/tmp/orbit-playwright/node_modules" \
  node website/scripts/dashboard-shots/capture.mjs \
  "http://localhost:7878/?workspace=ws_orbit" website/src/assets/dashboard \
  --run-detail <run-id>
```

Without an id, `--run-detail` opens the newest successful `task_pr_pipeline`
run in the Runs list. With no selection at all, the script captures every
image from the live workspace, which is useful for checking a release but
not for publishing.

For a published run-detail image, use the built-in sample instead of opening a
dashboard server. It serves this checkout's dashboard files locally and
intercepts every API read with made-up answers:

```bash
node website/scripts/dashboard-shots/capture.mjs \
  fixture://dashboard website/src/assets/dashboard --fixture-run-detail
```

This sample follows the dashboard files in the checkout, so it captures the
current run-detail view without reading a workspace, task, host registry or
run record.

The capture uses your installed Google Chrome (`channel: "chrome"`). On a
prepared Linux host, use the shared Playwright and Chromium kit instead:

```bash
. ~/.local/chromium-deps/env.sh
node website/scripts/dashboard-shots/capture.mjs \
  "http://localhost:7878/" .orbit/tmp/dashboard-shots --hosts-only
```

`PLAYWRIGHT_MODULE` selects the kit's Playwright module and bundled Chromium.
`--hosts-only` captures only the Fleet host registry from the selected live
dashboard's host file. If the live probe request fails, the image shows cached
registry data and the terminal says so; see the Fleet paragraph below.

The existing run-detail regression remains available with `npm --prefix website
run test:dashboard-capture`. It checks the header, timeline and unchanged API
response and keeps evidence under `.orbit/tmp/dashboard-capture-*`. Task
redaction covers all 2–5 uppercase ASCII-letter prefixes, including historical
ORB IDs; dates, counts and other labels remain. Inspect rendered pixels even
when the capture script sanitizes text.

## Manual Fleet capture QA

Use the prepared browser kit above. The local synthetic server serves the
checkout's dashboard assets and one local host plus unreachable `.invalid`
remotes; it does not contact those remotes. For each case start the server in
one terminal, then copy its printed dashboard URL into the capture command in
a second terminal with the browser kit sourced there too. Stop the server
with Ctrl-C after the capture finishes.
Use a separate output directory for each case.

```bash
node website/scripts/dashboard-shots/fleet-manual-server.mjs 6
# In another terminal, replace URL with the printed URL:
node website/scripts/dashboard-shots/capture.mjs 'URL' .orbit/tmp/fleet-6 --hosts-only
```

Repeat with `7` and `.orbit/tmp/fleet-7`. For the late-probe case start
`node website/scripts/dashboard-shots/fleet-manual-server.mjs 24 --hold`,
then run the capture with `.orbit/tmp/fleet-24` as its output. Wait for the
server to print `Live probe received; press Enter to release it.` before
pressing Enter in that server terminal. An early Enter leaves the probe held;
the printed request is the checkpoint that the live request arrived before
release. Wait for `Probe released.` and the capture to finish.

Open each `dashboard-hosts.png` and inspect the pixels: six hosts should be
settled cards, seven settled compact rows, and 24 settled compact rows after
the held probe. Each should show its unreachable-host notice and the complete
last host, with no log ticker. Save all three images as QA evidence and record
the observed probe checkpoint and release for the 24-host case.

The browser viewport is 1440 × 900 CSS pixels at device scale factor 2, and
taller for Automation (1100), the task list and run detail (1600), and the
Tasks dock (1800) so their panels fit. The Fleet capture waits for the live
host probes to finish, then grows the viewport to fit every host card or
compact row. Every crop stops above the log ticker along the bottom edge, which
prints host paths. The Fleet crop includes the
page heading and the full Hosts list; per-host diagnostics stay in the details
dialog.

If the live registry request times out or fails (the browser aborts it after
30 seconds), Fleet keeps the cached registry it listed first, whose remote rows
read Unprobed, and shows a "Host checks failed" notice above the list. The
capture still writes the full Hosts crop and exits 0, but prints a `warning:`
line that the image shows cached registry data, not live probe results. Treat
that image as cached. A completed response that marks some hosts unreachable is
a live result and prints no warning.

Before committing, look at
each image for anything that shouldn't be public, including production task,
friction or run identifiers, a task title or a user name. Inspect the rendered
pixels even when the capture script sanitizes text.

| File | Size (px) | Shows | Used on |
|---|---|---|---|
| `dashboard-tasks.png` | 2880 × 1732 | The Tasks view with status filters, task cards, the Tasks dock's Drain, Notices, Residents and Log tabs, and host readings and clock in the rail foot | Quickstart, Use the Dashboard |
| `dashboard-approve-ship.png` | 1744 × 988 | Task cards with **Approve**, **View run**, and **Ship** actions | First Task |
| `dashboard-run-detail.png` | 2396 × 1636 | A synthetic successful `task_pr_pipeline` run, its Jobs › History back link, and step timeline | First Task |
| `dashboard-drain-card.png` | 720 × 1750 | The Tasks dock's Drain, Notices, Residents and Log tabs, throttle status, and Start a window steppers | Delivery Workflows, Use the Dashboard |
| `dashboard-automation.png` | 2880 × 2084 | Automation → Routines with the sweep clock, filter, Next hour, two enabled routines and collapsed Paused group | Use the Dashboard, Schedule Recurring Work |
| `dashboard-hosts.png` | 2382 × 974 | Fleet tabs and compact Hosts rows, with six unreachable remotes before the local host | Use the Dashboard |

The Automation image was regenerated on 2026-12-29 from this checkout's
dashboard assets (`crates/orbit-web/assets/dashboard`), not from the installed
`orbit` binary, which serves an older build. It shows the current For you
destination and Attention under Work, with no Leases item. At its 1440px
desktop capture width, the Drain rail link is hidden because the Tasks dock
sits beside the list; the link appears at 1315px and below. The Tasks image was
regenerated on 2027-01-01 from this checkout's dashboard assets with
`--fixture-core`; it shows For you ahead of Tasks in the rail. Its dock tabs
are Drain, Notices, Residents and Log. The `--fixture-core` fixture answers
`/api/tasks?group=status` with one section per status, as the Tasks board reads
it, and gives the in-progress job the demo host's `machine_id`. It supplies
three Backlog rows, and its drain readiness lists all three, so the Approve and
Ship shot frames the list through its third row. It answers `/api/attention`
with an envelope in which the six unreachable remotes degrade the read. It
answers `/api/diagnostics/backlog_forecast` with a stored synthetic forecast of
four tasks, so the Tasks image's Drain pane shows time to drain, cost and tokens
rather than "Backlog forecast unavailable". The Automation fixture has two
enabled routines and one paused routine.

The Drain card and Hosts images were regenerated on 2026-11-29 with
`--fixture-core`. The Approve and Ship image was last regenerated on
2026-11-07; the run-detail image was regenerated on 2026-12-28 with
`--fixture-run-detail`.

The run-detail image is a synthetic successful `task_pr_pipeline` sample with
made-up task and host labels; its dates and timing are illustrative. Live
run-detail captures replace identifier-shaped task, friction and run labels
in the capture DOM, but may still contain task titles, user names, host names
or paths. Inspect the rendered pixels before publishing a live capture.
