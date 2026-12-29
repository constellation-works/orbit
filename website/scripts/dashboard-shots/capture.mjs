// Capture the dashboard screenshots the docs use from a running dashboard.
//
//   node capture.mjs <dashboard-url> <out-dir> [--hosts-only|--fixture-core|--fixture-run-detail|--run-detail [run-id]]
//
// <dashboard-url> selects one workspace, e.g.
// http://localhost:7878/?workspace=ws_orbit. The script only reads: it opens
// tabs and a run's detail, and never presses an action button.
// Needs Playwright and a browser; see README.md for the prepared-host kit.
import { mkdir, readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { chromium } = process.env.PLAYWRIGHT_MODULE
  ? await import(process.env.PLAYWRIGHT_MODULE)
  : require("playwright");

const [base, outDir, selection, runId] = process.argv.slice(2);
const SELECTIONS = ["--hosts-only", "--fixture-core", "--fixture-run-detail", "--run-detail"];
if (!base || !outDir || (selection && !SELECTIONS.includes(selection)) || (runId && selection !== "--run-detail")) {
  console.error("usage: node capture.mjs <dashboard-url> <out-dir> [--hosts-only|--fixture-core|--fixture-run-detail|--run-detail [run-id]]");
  process.exit(2);
}
await mkdir(outDir, { recursive: true });

const WIDTH = 1440;
const HEIGHT = 900;
const browser = await chromium.launch(process.env.PLAYWRIGHT_MODULE ? {} : { channel: "chrome" });
let fixtureServer = null;
let pageBase = base;
if (selection === "--fixture-run-detail") {
  const dashboardRoot = path.resolve(fileURLToPath(new URL("../../../crates/orbit-web/assets/dashboard/", import.meta.url)));
  const cssFiles = [
    "base.css", "shell.css", "components.css", "tasks.css", "task-detail.css", "markdown.css", "runs.css",
    "run-detail.css", "delivery.css", "dock.css", "log-tail.css", "audit.css", "health.css", "for-you.css", "forecast.css",
    "experiments.css", "scoreboard.css", "agents.css", "knowledge.css", "automation.css", "drain.css",
    "settings.css", "fleet.css", "plugins.css", "notices.css", "touch.css",
  ];
  fixtureServer = createServer(async (request, response) => {
    const requestPath = new URL(request.url || "/", "http://fixture").pathname;
    const staticPath = requestPath.startsWith("/static/") ? requestPath.slice("/static/".length) : requestPath.replace(/^\/+/, "");
    const relativePath = decodeURIComponent(staticPath) || "index.html";
    if (relativePath === "dashboard.css") {
      const body = (await Promise.all(cssFiles.map((name) => readFile(path.join(dashboardRoot, "css", name), "utf8")))).join("");
      response.writeHead(200, { "Content-Type": "text/css; charset=utf-8" }).end(body);
      return;
    }
    const file = path.resolve(dashboardRoot, relativePath);
    if (file !== dashboardRoot && !file.startsWith(`${dashboardRoot}${path.sep}`)) {
      response.writeHead(403).end();
      return;
    }
    try {
      const body = await readFile(file);
      const contentType = {
        ".css": "text/css; charset=utf-8",
        ".html": "text/html; charset=utf-8",
        ".js": "text/javascript; charset=utf-8",
        ".svg": "image/svg+xml",
        ".woff2": "font/woff2",
      }[path.extname(file)] || "application/octet-stream";
      response.writeHead(200, { "Content-Type": contentType }).end(body);
    } catch {
      response.writeHead(404).end();
    }
  });
  await new Promise((resolve, reject) => {
    fixtureServer.once("error", reject);
    fixtureServer.listen(0, "127.0.0.1", resolve);
  }).catch(async (error) => {
    await browser.close();
    throw error;
  });
  pageBase = `http://127.0.0.1:${fixtureServer.address().port}/?workspace=ws_demo`;
}
const page = await browser.newPage({
  viewport: { width: WIDTH, height: HEIGHT },
  deviceScaleFactor: 2,
  colorScheme: "dark",
  locale: "en-GB",
  timezoneId: "America/Los_Angeles",
});
if (selection === "--fixture-run-detail") {
  page.on("pageerror", (error) => console.error(`browser error: ${error.message}`));
  page.on("console", (message) => {
    if (message.type() === "error") console.error(`browser console: ${message.text()}`);
  });
  page.on("requestfailed", (request) => console.error(`request failed: ${request.url()} ${request.failure()?.errorText || ""}`));
  page.on("response", (response) => {
    if (response.status() >= 400) console.error(`response ${response.status()}: ${response.url()}`);
  });
}
const settle = (ms = 1200) => page.waitForTimeout(ms);
// The fixture holds admissions on a CPU throttle only for the Drain shot, so
// the other captures keep their unthrottled host.
let drainThrottled = false;

const RUN_DETAIL_FIXTURE_ID = "jrun-20261008-0726-c1";
const RUN_DETAIL_FIXTURE = {
  workspace_id: "ws_demo",
  run: {
    run_id: RUN_DETAIL_FIXTURE_ID,
    job_id: "task_pr_pipeline",
    attempt: 1,
    state: "success",
    started_at: "2026-10-08T07:03:00-07:00",
    finished_at: "2026-10-08T07:26:47-07:00",
    duration_ms: 1_427_000,
    tasks: [{ id: "DEMO-006", title: "Refresh a sample guide" }],
    executed_on: { machine_id: "hm_demo_local", machine_name: "local-demo" },
    child_dispatches: [],
  },
  steps: [
    "worktree", "review_preflight", "resume_candidate", "implement_bundle", "implement_one",
    "commit", "prepare_branch", "sync_base", "validate", "review_gate_admit", "push",
    "pr_open", "promote_tasks", "landing_review_gate_admit", "landing_review_gate_settle",
    "complete_pr", "re_review_gate_admit", "re_review_gate_settle", "finalize", "record_result", "finish",
  ].map((target_id, step_index) => {
    const start = Date.parse("2026-10-08T07:03:00-07:00") + step_index * 68_000;
    const duration_ms = step_index === 4 ? 6 * 60_000 : (step_index % 5 + 1) * 12_000;
    return {
      step_index,
      target_type: "activity",
      target_id,
      state: "success",
      started_at: new Date(start).toISOString(),
      finished_at: new Date(start + duration_ms).toISOString(),
      duration_ms,
      exit_code: 0,
      agent_executions: [],
    };
  }),
};

// A live dashboard keeps log streams open, so the network never goes idle:
// load the page, then wait for the element each shot needs.
async function open(hash, ready) {
  const url = new URL(pageBase);
  url.hash = hash;
  await page.goto(url.href, { waitUntil: "domcontentloaded" });
  await page.locator(ready).first().waitFor();
  await settle();
}

if (selection === "--fixture-core" || selection === "--fixture-run-detail") {
  // Safe, synthetic content for the screenshots published in the docs. All
  // API reads are intercepted so the capture cannot include data from the
  // live workspace or host file of the dashboard server. The page clock is
  // pinned to the fixture's morning so relative times ("in 1 h 4 min") and
  // the refresh clock come out the same on every capture.
  await page.clock.setFixedTime(new Date("2026-10-08T07:26:47-07:00"));
  const resources = {
    sample_age_seconds: 8,
    max_age_seconds: 60,
    stale: false,
    throttle: false,
    thresholds: { enabled: true },
    cpu: { percent: 32, severity: "ok" },
    memory: { percent: 48, severity: "ok" },
    disk: { percent: 27, severity: "ok" },
    pressures: [],
    reason: "No sustained resource pressure",
  };
  // The Tasks dock's backlog forecast, in the stored shape forecast-summary.js
  // reads: time to drain, cost and tokens quantiles with no unavailable flags,
  // for the fixture's three Backlog rows and one in-progress task.
  const backlogForecast = {
    served_from: "stored",
    generated_at: "2026-10-08T07:12:00-07:00",
    backlog: { backlog: 3, in_progress: 1 },
    forecast: {
      tasks: 4,
      time_to_drain_hours: { p50: 5.4, p90: 9.8 },
      usd: { p50: 38.2, p90: 61.5 },
      tokens: { p50: 1240000, p90: 1900000 },
    },
  };
  const workspace = { id: "ws_demo", name: "dashboard-demo", role: "owner", owner_machine_id: "hm_demo_local", status: "active" };
  const unavailableHosts = [
    ["build-box", "BOX"],
    ["build-cache", "CACHE"],
    ["build-linux", "LNX"],
    ["build-macos", "MAC"],
    ["release-runner", "REL"],
    ["test-worker", "TEST"],
  ].map(([name, taskPrefix], index) => ({
    name, machine_id: `hm_demo_remote_${index + 1}`, ssh: `${name}.invalid`, task_prefix: taskPrefix,
    local: false, legacy: false, reachable: false,
    error: { code: "unreachable_destination", message: `ssh: Could not resolve hostname ${name}.invalid` },
    binary_version: null, protocol_fingerprint: null, skew: false, skew_fields: [], workspaces: [],
  }));
  await page.route("**/api/**", async (route) => {
    if (route.request().headers().accept?.includes("text/event-stream")) {
      await route.fulfill({
        status: 200,
        contentType: "text/event-stream",
        body: ": synthetic fixture" + String.fromCharCode(10, 10),
      });
      return;
    }
    const { pathname } = new URL(route.request().url());
    let payload = [];
    switch (pathname) {
      case "/api/workspaces":
        payload = [{ id: "ws_demo", name: "dashboard-demo", status: "active", is_default: true }];
        break;
      case "/api/hosts":
        // An isolated demo registry: one serving host and six intentionally
        // unreachable `.invalid` remotes. Seven rows exercise Fleet's compact
        // view, which puts unreachable hosts first, without publishing names.
        payload = {
          host_file: "~/.orbit/hosts.toml",
          legacy: false,
          generation: 0,
          load_error: null,
          host_edit: { authorized: true, reason: null },
          hosts: [
            {
              name: "local-demo", machine_id: "hm_demo_local", ssh: null, task_prefix: "DEMO", local: true, legacy: false,
              reachable: true, error: null, binary_version: "0.28.1", protocol_fingerprint: "e7525a3b5f1e", skew: false, skew_fields: [],
              workspaces: [workspace],
            },
            ...unavailableHosts,
          ],
        };
        break;
      case "/api/dashboard/chrome": {
        const reply = (body) => ({ status: 200, body: JSON.stringify(body) });
        payload = {
          notices: reply({ items: [], total: 0, limit: 100, truncated: false }),
          summary: reply({ events: 14, failed_runs: 1, window: "24h" }),
          routines: reply({
            machine_name: "local-demo",
            controls_authorized: true,
            capabilities: {},
            session_explanation: "Synthetic dashboard fixture.",
            routines: [],
          }),
          failures: reply({ failing: [] }),
        };
        break;
      }
      case "/api/tasks": {
        const items = [
          { id: "DEMO-004", title: "Add hello.txt containing hello", status: "proposed", priority: "medium", crew: "demo" },
          {
            id: "DEMO-003", title: "Build the website", status: "in-progress", priority: "medium", crew: "demo",
            job_run_id: "jrun-20261008-0712-c1", job_run_machine: { machine_id: "hm_demo_local", machine_name: "local-demo" },
          },
          { id: "DEMO-001", title: "Refresh the dashboard guide", status: "backlog", priority: "medium", crew: "demo" },
          { id: "DEMO-002", title: "Document delivery capacity", status: "backlog", priority: "low", crew: "demo" },
          { id: "DEMO-005", title: "Add a workspace health guide", status: "backlog", priority: "low", crew: "demo" },
        ];
        // The Tasks board reads `group=status`: one section per status, with its
        // true total and the rows it read. Empty statuses still get a section.
        if (new URL(route.request().url()).searchParams.get("group") === "status") {
          const sections = ["in-progress", "review", "blocked", "proposed", "backlog"].map((status) => {
            const rows = items.filter((task) => task.status === status);
            return { status, total: rows.length, items: rows, next_cursor: null };
          });
          payload = { total: items.length, sections };
        } else {
          payload = { items, total: items.length, limit: 50, truncated: false };
        }
        break;
      }
      case "/api/crews":
        payload = { default_crew: "demo", crews: [{ name: "demo", model: "fixture" }] };
        break;
      case "/api/attention":
        // The Attention view and its rail badge read this envelope. The demo
        // registry's six unreachable remotes degrade the read, as they do in Fleet.
        payload = {
          items: [],
          hosts: [
            { name: "local-demo", machine_id: "hm_demo_local", reachability: "reachable" },
            ...unavailableHosts.map(({ name, machine_id }) => ({ name, machine_id, reachability: "unreachable" })),
          ],
          degraded: [],
          acknowledged: [],
        };
        break;
      case "/api/audit/summary":
        payload = { events: 14, failed_runs: 1, window: "24h" };
        break;
      case "/api/host/resources":
        payload = resources;
        break;
      case "/api/tasks/locks":
        payload = {
          by_task: [{
            id: "DEMO-003", title: "Build the website", status: "in-progress", job_run_id: "jrun-20261008-0712-c1",
            context_files: ["website/dashboard.md"],
          }],
          total_locked: 1,
          total_tasks: 1,
        };
        break;
      case "/api/workflows/auto/readiness":
        payload = {
          capacity: {
            drain_phase: "idle", active_leaf_runs: 1, max_active_leaf_runs: 5, free_slots: 4,
            ...(drainThrottled && {
              resource_throttle: { resources: [{ resource: "cpu", percent: 164, high_percent: 90, resume_percent: 75, since: "2026-10-08T07:12:00-07:00" }] },
            }),
          },
          tasks: [
            drainThrottled
              ? { task_id: "DEMO-001", status: "backlog", eligible: false, reason: "resource_throttled" }
              : { task_id: "DEMO-001", status: "backlog", eligible: true, reason: "ready" },
            {
              task_id: "DEMO-002",
              status: "backlog",
              eligible: false,
              reason: "conflict_deferred",
              blocking_task_ids: ["DEMO-003"],
              conflicts: [{ requested_file: "file:website/dashboard.md", blocking_task_id: "DEMO-003" }],
            },
            // The fixture's third Backlog row, so the drain snapshot covers every row.
            drainThrottled
              ? { task_id: "DEMO-005", status: "backlog", eligible: false, reason: "resource_throttled" }
              : { task_id: "DEMO-005", status: "backlog", eligible: true, reason: "ready" },
          ],
          controls_authorized: true,
          auto_concurrency: { mode: "enforce", source: "configured", configured_mode: "enforce" },
        };
        break;
      case "/api/routines":
        payload = {
          machine_name: "local-demo",
          controls_authorized: true,
          capabilities: Object.fromEntries(["routine_toggle", "job_run", "clock_service", "clock_cadence"].map((key) => [key, { authorized: true, reason: null }])),
          session_explanation:
            "Session access: this dashboard server has operator authority. Actions also check workspace and machine selection. Mint creates a task without starting delivery; bounded-window submission has separate permissions.",
          cron_zone: { name: "America/Los_Angeles", offset_seconds: -25200 },
          clock: {
            enabled: true, loaded: true, running: true, provider: "systemd", schedulable: true, health: "healthy",
            configured_cadence_seconds: 60, effective_cadence_seconds: 60, last_tick_at: "2026-10-08T07:26:02-07:00", next_tick_at: null,
          },
          routines: [
            { name: "docs-check", source: "dashboard-demo", target: "job:website_check", enabled: true, effective: true, cron: "0 9 * * 1", next_due: "2026-10-12T09:00:00-07:00" },
            { name: "task-review", source: "dashboard-demo", target: "job:task_review", enabled: true, effective: true, cron: "*/30 * * * *", next_due: "2026-10-08T07:30:00-07:00" },
            { name: "release-notes", source: "dashboard-demo", target: "job:release_notes", enabled: false, effective: false, cron: "0 12 * * 5", next_due: "2026-10-09T12:00:00-07:00" },
          ],
        };
        break;
      case "/api/diagnostics/backlog_forecast":
        payload = backlogForecast;
        break;
      case "/api/job-runs":
        payload = { items: [], total: 0, limit: 100, truncated: false };
        break;
      default:
        if (pathname === `/api/runs/${RUN_DETAIL_FIXTURE_ID}`) {
          payload = RUN_DETAIL_FIXTURE;
        } else if (pathname === `/api/runs/${RUN_DETAIL_FIXTURE_ID}/events`) {
          payload = new URL(route.request().url()).searchParams.has("kind")
            ? []
            : { events: [], total: 0, offset: 0 };
        } else if (pathname === `/api/runs/${RUN_DETAIL_FIXTURE_ID}/logs`) {
          payload = [];
        } else if (pathname.endsWith("/host/resources")) {
          payload = resources;
        } else if (pathname.endsWith("/workflows/auto/readiness")) {
          payload = {
            capacity: { drain_phase: "idle", active_leaf_runs: 1, max_active_leaf_runs: 5, free_slots: 4, pull_drain_run_id: null },
            tasks: [],
          };
        }
        break;
    }
    // Fleet drains: the demo workspace's row, and each unreachable remote's error.
    if (pathname.endsWith("/fleet/drains")) {
      const unreachableHost = unavailableHosts.find(({ name }) => pathname === `/api/on/${encodeURIComponent(name)}/fleet/drains`);
      if (unreachableHost) {
        await route.fulfill({
          status: 502,
          json: { error: unreachableHost.error.message, code: unreachableHost.error.code },
        });
        return;
      }
      payload = {
        items: [{
          workspace_id: "ws_demo", workspace_name: "dashboard-demo", phase: "idle", slots_used: 1, slots_ceiling: 5,
          eligible_count: drainThrottled ? 0 : 1, counts_truncated: false, top_wait_reason: "conflict_deferred",
          holds: drainThrottled ? ["cpu throttled"] : [],
        }],
      };
    }
    await route.fulfill({ json: payload });
  });
}

// Clip to the union of the given boxes, padded, and never into the log ticker
// along the bottom edge: it prints host paths.
async function shot(name, targets, pad = 12) {
  const boxes = [];
  for (const t of targets) boxes.push(typeof t.boundingBox === "function" ? await t.boundingBox() : t);
  const viewport = page.viewportSize();
  const logTop = (await page.locator("#log-statusbar").boundingBox())?.y ?? Infinity;
  const x = Math.max(0, Math.min(...boxes.map((b) => b.x)) - pad);
  const y = Math.max(0, Math.min(...boxes.map((b) => b.y)) - pad);
  const right = Math.min(viewport.width, Math.max(...boxes.map((b) => b.x + b.width)) + pad);
  const bottom = Math.min(logTop, viewport.height, Math.max(...boxes.map((b) => b.y + b.height)) + pad);
  const file = path.join(outDir, `${name}.png`);
  await page.screenshot({ path: file, clip: { x, y, width: right - x, height: bottom - y } });
  console.log(`wrote ${file}`);
}

async function tall(height, fn) {
  await page.setViewportSize({ width: WIDTH, height });
  await settle(600);
  try {
    await fn();
  } finally {
    await page.setViewportSize({ width: WIDTH, height: HEIGHT });
    await settle(600);
  }
}

// Show the Fleet heading and host cards or compact rows, but leave per-host
// diagnostics in the dialog, which can contain machine-local details.
async function hostTargets() {
  const targets = [
    page.locator("#fleet-controls h1"),
    ...await page.locator("#fleet-body .fleet-host-card, #fleet-body .fleet-row").all(),
  ];
  const add = page.locator("#fleet-controls .host-add-open");
  if (await add.count()) targets.unshift(add);
  return targets;
}

// The viewport height that puts every target above the log ticker.
async function hostsHeight() {
  const targets = await hostTargets();
  const boxes = (await Promise.all(targets.map((target) => target.boundingBox()))).filter(Boolean);
  const contentBottom = Math.max(...boxes.map((box) => box.y + box.height));
  const viewport = page.viewportSize();
  const logBar = await page.locator("#log-statusbar").boundingBox();
  const logBarHeight = logBar ? viewport.height - logBar.y : 0;
  return Math.ceil(contentBottom + logBarHeight + 1);
}

// When the whole live probe request times out or fails, Fleet keeps the cached
// registry and shows this notice above the list. Unreachable rows in a
// completed response are live results and raise no notice.
const PROBE_FAILED = "Host checks failed:";

// The failure reason from Fleet's notice, or null when the live probe completed.
async function liveProbeFailure() {
  const notice = page.locator("#fleet-body .host-notice", { hasText: PROBE_FAILED }).first();
  if (!(await notice.count())) return null;
  // The notice reads "Host checks failed: <reason>. Use Reload to try again."
  // and a Dismiss button follows it.
  const text = await notice.textContent();
  return text.match(/Host checks failed: (.+?)\. Use Reload/)?.[1] ?? "the request did not complete";
}

async function hostsShot() {
  await open("fleet/hosts", "#fleet-body .fleet-host-card, #fleet-body .fleet-row");
  // The first read lists remote hosts unprobed. Fleet disables Reload while
  // the live probes run and enables it again when they finish, whether they
  // returned or failed. The page aborts a live request after 30 seconds, so
  // allow longer than that. Measure only after that render.
  await page.locator("#fleet-controls .fleet-reload:not([disabled])").waitFor({ timeout: 60_000 });
  const failure = await liveProbeFailure();
  if (failure) {
    console.warn(`warning: Fleet's live host probe failed (${failure}); the Hosts image shows the cached registry, not live probe results`);
  }
  await tall(Math.max(HEIGHT, await hostsHeight()), async () => {
    // Fleet's follow-up reads can still move the last row, so grow the
    // viewport until the list fits before cropping.
    for (let attempt = 0; attempt < 5; attempt += 1) {
      const needed = await hostsHeight();
      if (needed <= page.viewportSize().height) break;
      await page.setViewportSize({ width: WIDTH, height: needed });
      await settle(600);
    }
    await shot("dashboard-hosts", await hostTargets(), 0);
  });
}

// A pull-request run: its header and step timeline. Without a run id, the
// newest successful `task_pr_pipeline` run in the Runs list.
async function runDetailShot(id) {
  if (id) {
    await open(`runs/${id}`, "#run-detail-panel .gantt-panel");
  } else {
    await open("diagnostics/runs", ".runs-row");
    await page.locator(".tab-pane.active button", { hasText: /^All$/ }).click();
    await settle();
    const run = page.locator(".runs-row").filter({ hasText: "task_pr_pipeline" }).filter({ hasText: "success" }).first();
    await run.locator(":scope > *:nth-child(2)").click();
    await page.locator("#run-detail-panel .gantt-panel").waitFor();
  }
  await tall(1600, async () => {
    const panel = page.locator("#run-detail-panel");
    // Public captures retain the dated run's counts and timeline, but omit
    // the live store's artifact identifiers. This edits only the capture DOM.
    await panel.evaluate((root) => {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode;
        node.textContent = node.textContent
          // Run IDs must go first: uppercase JRUN also has a task-shaped prefix.
          .replace(/\bjrun-\d{8}-\d{4}-[a-z0-9]+\b/gi, "demo-run")
          // Machine task prefixes are 2–5 uppercase ASCII letters, including
          // the persisted legacy ORB prefix. Redact every ID-shaped token.
          .replace(/\b[A-Z]{2,5}-\d+\b/g, "demo-task")
          .replace(/\bF\d{4}-\d{2}-\d+\b/g, "demo-friction");
      }
    });
    await shot("dashboard-run-detail", [panel.locator(":scope > header"), panel.locator(".gantt-panel")], 0);
  });
}

if (selection === "--hosts-only" || selection === "--run-detail" || selection === "--fixture-run-detail") {
  try {
    if (selection === "--hosts-only") await hostsShot();
    else await runDetailShot(selection === "--fixture-run-detail" ? RUN_DETAIL_FIXTURE_ID : runId);
  } finally {
    await browser.close();
    if (fixtureServer) await new Promise((resolve, reject) => fixtureServer.close((error) => error ? reject(error) : resolve()));
  }
  process.exit(0);
}

await open("tasks?status=in-progress,review,blocked,proposed,backlog", "#tasks-body .row");
// The Tasks page leaves host telemetry to its slower polling cadence. Wait
// for the fixture's sample so the rail foot shows real demo readings.
if (selection === "--fixture-core") {
  await page.waitForFunction(() => document.querySelector("#host-block")?.classList.contains("ok"), null, { timeout: 15000 });
}

// The whole Tasks view: the top bar with host resources and the refresh
// clock, the rail, the status cards, and the Drain dock beside them.
await shot("dashboard-tasks", [{ x: 0, y: 0, width: WIDTH, height: HEIGHT }], 0);

// The task list from its header through the end of the Backlog card:
// Awaiting approval with Approve, in-flight work, and backlog rows with Ship.
await tall(1600, async () => {
  const end = await page.evaluate(() => {
    const kids = [...document.querySelectorAll("#tasks-body > *")];
    const at = kids.findIndex((k) => k.matches(".group-header") && /Backlog/.test(k.textContent));
    const rows = kids.slice(at + 1).filter((k) => k.matches(".row:not(.header)")).slice(0, 3);
    const b = rows.at(-1).getBoundingClientRect();
    return { x: b.x, y: b.y, width: b.width, height: b.height };
  });
  await shot("dashboard-approve-ship", [page.locator("main.tasks-layout > .controls"), end]);
});

// The Tasks dock: auto-drain status, its throttle note and Start a window.
drainThrottled = true;
await tall(1800, async () => {
  await open("tasks?dock=drain", "#auto-drain-panel .drain-throttle-line");
  await shot("dashboard-drain-card", [page.locator("#side-dock .dock-head"), page.locator("#auto-drain-panel"), page.locator("#auto-drain-quick-start")], 12);
});
drainThrottled = false;

// Automation: the workspace's routines and whether each will fire.
await page.locator('button.tab[data-tab="operations"]').click();
await settle();
await tall(1100, async () => {
  await shot("dashboard-automation", [page.locator(".topbar"), page.locator("#routines-panel"), page.locator("#meta-text")], 24);
});

if (selection !== "--fixture-core") await runDetailShot();

await hostsShot();
await browser.close();
