// Regression for `capture.mjs --hosts-only`: the Fleet crop must hold every
// host row, including when the live host probes finish after the capture
// opened the page. It runs the unmodified capture script against the real
// dashboard assets and a loopback registry of synthetic hosts.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";

const repoRoot = fileURLToPath(new URL("../../", import.meta.url));
const captureScript = fileURLToPath(new URL("dashboard-shots/capture.mjs", import.meta.url));
const assetsDir = path.join(repoRoot, "crates/orbit-web/assets/dashboard");
const require = createRequire(import.meta.url);
const playwrightModule = process.env.PLAYWRIGHT_MODULE
  || pathToFileURL(require.resolve("playwright")).href;
const scratchRoot = path.join(repoRoot, ".orbit/tmp");
await mkdir(scratchRoot, { recursive: true });
const scratch = await mkdtemp(path.join(scratchRoot, "dashboard-fleet-capture-"));

// The server embeds the stylesheet as one file, in the order assets.rs lists.
const assetsRs = await readFile(path.join(repoRoot, "crates/orbit-web/src/assets.rs"), "utf8");
const cssFiles = [...assetsRs.matchAll(/include_str!\("\.\.\/assets\/dashboard\/(css\/[^"]+)"\)/g)].map((m) => m[1]);
assert.ok(cssFiles.length > 0, "the stylesheet order must be readable from assets.rs");
const css = (await Promise.all(cssFiles.map((file) => readFile(path.join(assetsDir, file), "utf8")))).join("");
const types = { ".js": "application/javascript", ".woff2": "font/woff2", ".html": "text/html" };

const workspace = { id: "ws_demo", name: "dashboard-demo", role: "owner", owner_machine_id: "hm_demo_local", status: "active" };
function registry(count, probed) {
  const remotes = Array.from({ length: count - 1 }, (_, index) => {
    const name = `remote-${String(index + 1).padStart(2, "0")}`;
    return {
      name, machine_id: `hm_demo_remote_${index + 1}`, ssh: `${name}.invalid`, task_prefix: `R${index + 1}`,
      local: false, legacy: false, binary_version: null, protocol_fingerprint: null, skew: false, skew_fields: [], workspaces: [],
      ...(probed
        ? { reachable: false, error: { code: "unreachable_destination", message: `ssh: Could not resolve hostname ${name}.invalid` } }
        : { reachable: null, error: null }),
    };
  });
  const local = {
    name: "local-demo", machine_id: "hm_demo_local", ssh: null, task_prefix: "DEMO", local: true, legacy: false,
    reachable: true, error: null, binary_version: "0.28.1", protocol_fingerprint: "e7525a3b5f1e", skew: false, skew_fields: [],
    workspaces: [workspace],
  };
  return { host_file: "~/.orbit/hosts.toml", legacy: false, generation: 0, load_error: null, host_edit: { authorized: true, reason: null }, hosts: [local, ...remotes] };
}

// `held` makes the live probe wait for `release()`, so the capture can measure
// the unprobed list first.
function dashboard(count, { held }) {
  const state = { requests: [], probes: 0, release: () => {} };
  const gate = held ? new Promise((resolve) => { state.release = resolve; }) : Promise.resolve();
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, "http://localhost");
    state.requests.push({ method: request.method, url: request.url });
    const json = (status, body) => {
      response.writeHead(status, { "Content-Type": "application/json" });
      response.end(JSON.stringify(body));
    };
    if (url.pathname === "/__release") {
      state.release();
      response.end();
      return;
    }
    if (url.pathname.startsWith("/api/")) {
      if (url.pathname === "/api/hosts") {
        if (url.searchParams.get("probe") === "false") return json(200, registry(count, false));
        state.probes += 1;
        await gate;
        return json(200, registry(count, true));
      }
      if (url.pathname.startsWith("/api/on/")) return json(502, { error: "ssh: Could not resolve hostname", code: "unreachable_destination" });
      if (url.pathname === "/api/workspaces") return json(200, [{ id: workspace.id, name: workspace.name, status: "active", is_default: true }]);
      return json(200, url.pathname === "/api/dashboard/chrome" ? {} : []);
    }
    const route = url.pathname === "/" ? "index.html" : url.pathname.replace(/^\/static\//, "");
    if (route === "dashboard.css") {
      response.writeHead(200, { "Content-Type": "text/css" });
      return response.end(css);
    }
    try {
      const body = await readFile(path.join(assetsDir, route));
      response.writeHead(200, { "Content-Type": types[path.extname(route)] ?? "application/octet-stream" });
      response.end(body);
    } catch {
      response.writeHead(404);
      response.end();
    }
  });
  return { server, state };
}

// Observe the real page immediately before the real screenshot. The probe is
// released at the capture's first viewport resize, or after a delay when the
// capture waits for the probe first. The capture script runs unmodified.
const wrapper = path.join(scratch, "observe-playwright.mjs");
await writeFile(wrapper, `
import { writeFile } from "node:fs/promises";
import { chromium as realChromium } from ${JSON.stringify(playwrightModule)};
export const chromium = {
  async launch() {
    const browser = await realChromium.launch(${process.env.PLAYWRIGHT_MODULE ? "{}" : '{ channel: "chrome" }'});
    const newPage = browser.newPage.bind(browser);
    browser.newPage = async (...args) => {
      const page = await newPage(...args);
      const release = () => fetch(process.env.FLEET_RELEASE_URL).catch(() => {});
      const timer = process.env.FLEET_RELEASE_URL ? setTimeout(release, 4000) : null;
      const resize = page.setViewportSize.bind(page);
      page.setViewportSize = async (...size) => {
        if (timer) { clearTimeout(timer); await release(); }
        return resize(...size);
      };
      const screenshot = page.screenshot.bind(page);
      page.screenshot = async (options) => {
        const evidence = await page.evaluate(() => {
          const bottom = (node) => node.getBoundingClientRect().bottom;
          const rows = [...document.querySelectorAll("#fleet-body .fleet-host-card, #fleet-body .fleet-row")];
          return {
            rows: rows.length,
            lastRowBottom: Math.max(...rows.map(bottom)),
            logTop: document.querySelector("#log-statusbar")?.getBoundingClientRect().top ?? null,
            reloadEnabled: !document.querySelector("#fleet-controls .fleet-reload")?.disabled,
            downNotice: document.querySelector(".fleet-down-notice")?.textContent ?? null,
            innerHeight,
          };
        });
        await writeFile(options.path + ".json", JSON.stringify({ ...evidence, clip: options.clip }, null, 2));
        return screenshot(options);
      };
      return page;
    };
    return browser;
  }
};
`);

async function capture(label, count, { held }) {
  const { server, state } = dashboard(count, { held });
  const dir = path.join(scratch, label);
  try {
    await new Promise((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", resolve);
    });
    const base = `http://127.0.0.1:${server.address().port}`;
    await promisify(execFile)(process.execPath, [captureScript, `${base}/?workspace=${workspace.id}`, dir, "--hosts-only"], {
      env: {
        ...process.env,
        PLAYWRIGHT_MODULE: pathToFileURL(wrapper).href,
        ...(held ? { FLEET_RELEASE_URL: `${base}/__release` } : {}),
      },
      timeout: 120_000,
    });
    const png = path.join(dir, "dashboard-hosts.png");
    const evidence = JSON.parse(await readFile(`${png}.json`, "utf8"));
    const image = await readFile(png);
    assert.deepEqual(image.subarray(0, 8), Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), `${label}: capture must write a real PNG`);
    assert.equal(evidence.rows, count, `${label}: every host row must be on the page`);
    assert.ok(evidence.reloadEnabled, `${label}: the capture must wait for the host probes`);
    assert.ok(state.probes > 0, `${label}: the page must run the live probe`);
    assert.match(evidence.downNotice ?? "", /unreachable/, `${label}: the settled list shows its unreachable-host notice`);
    const { clip } = evidence;
    assert.ok(clip.y + clip.height >= evidence.lastRowBottom - 1, `${label}: the crop ends at ${clip.y + clip.height} above the last row's bottom ${evidence.lastRowBottom}`);
    assert.ok(clip.y + clip.height <= evidence.logTop, `${label}: the crop must stop above the log ticker`);
    assert.ok(Math.abs(image.readUInt32BE(20) - clip.height * 2) <= 2, `${label}: the PNG height must be the crop height`);
    console.log(`${label}: ${evidence.rows} rows, crop ends at ${clip.y + clip.height}, last row ends at ${evidence.lastRowBottom}, ticker at ${evidence.logTop}`);
  } finally {
    server.closeAllConnections();
    await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
}

// Settled lists of cards and compact rows, then the probe finishing late.
await capture("settled-6", 6, { held: false });
await capture("settled-7", 7, { held: false });
await capture("probe-late-24", 24, { held: true });
console.log(`Dashboard Fleet capture regression passed; inspect ${scratch}`);
