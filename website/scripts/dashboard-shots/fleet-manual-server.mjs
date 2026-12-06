// Local synthetic data source for manual Fleet screenshot QA.
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";

const repoRoot = fileURLToPath(new URL("../../../", import.meta.url));
const assetsDir = path.join(repoRoot, "crates/orbit-web/assets/dashboard");

// The server embeds the stylesheet as one file, in the order assets.rs lists.
const assetsRs = await readFile(path.join(repoRoot, "crates/orbit-web/src/assets.rs"), "utf8");
const cssFiles = [...assetsRs.matchAll(/include_str!\("\.\.\/assets\/dashboard\/(css\/[^"]+)"\)/g)].map((m) => m[1]);
if (cssFiles.length === 0) throw new Error("Cannot read stylesheet order from assets.rs");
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
  const state = { probes: 0, release: () => {} };
  const gate = held ? new Promise((resolve) => { state.release = resolve; }) : Promise.resolve();
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, "http://localhost");
    const json = (status, body) => {
      response.writeHead(status, { "Content-Type": "application/json" });
      response.end(JSON.stringify(body));
    };
    if (url.pathname.startsWith("/api/")) {
      if (url.pathname === "/api/hosts") {
        if (url.searchParams.get("probe") === "false") return json(200, registry(count, false));
        state.probes += 1;
        if (held) console.log("Live probe received; press Enter to release it.");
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

const count = Number(process.argv[2]);
const held = process.argv[3] === "--hold";
if (![6, 7, 24].includes(count) || (process.argv[3] && !held)) {
  console.error("usage: node fleet-manual-server.mjs <6|7|24> [--hold]");
  process.exit(2);
}
const { server, state } = dashboard(count, { held });
server.listen(0, "127.0.0.1", () => {
  console.log(`Dashboard: http://127.0.0.1:${server.address().port}/?workspace=ws_demo`);
});
if (held) {
  const input = createInterface({ input: process.stdin });
  input.on("line", () => {
    if (state.probes === 0) {
      console.log("No live probe received yet; still holding.");
      return;
    }
    state.release();
    console.log("Probe released.");
  });
}
