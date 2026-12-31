---
type: context
summary: "How to run manual QA from a managed lane, script dashboard captures safely, and isolate mutable test fixtures."
created_date: 2026-11-27
reader: "a contributor about to check a change by hand or write a state-mutating test"
question: "how do I check Orbit by hand, script dashboard captures, and isolate mutable test fixtures?"
---

# Checking Orbit by hand and in mutable fixtures

Run every manual check, `web serve` capture, and state-mutating test in a disposable workspace with inherited Orbit and Git authority cleared, so candidate code never opens or migrates live state.

**On this page**

- [Run manual QA from a managed lane](#run-manual-qa-from-a-managed-lane)
- [Script dashboard screenshots safely](#script-dashboard-screenshots-safely)
- [Write safe mutable fixtures in tests](#write-safe-mutable-fixtures-in-tests)
- [Run the runtime test suite on Linux, not on a Mac](#run-the-runtime-test-suite-on-linux-not-on-a-mac)

<a id="manual-qa-from-a-managed-lane"></a>

## Run manual QA from a managed lane

A managed lane is an Orbit worker shell or [job run](operating-model.md#tasks-and-delivery) that exports Orbit routing and authority. Never run a candidate build against your real home or the live checkout; give every manual run a disposable home, its own Git repository, and an explicit `--root`.

### Why a managed lane needs its own root

A managed lane exports `ORBIT_REGISTRY_ROOT`, `ORBIT_WORKSPACE`, `ORBIT_ROOT`, `ORBIT_MANAGED_RUN_CONTEXT`, `ORBIT_TASK_ID`, and dozens more variables. Overriding `HOME` alone or unsetting a few of them still lets a dev binary open the live global registry.

Run from a worktree with the real home, a candidate build opens the host's primary workspace `.orbit` and global store. Opening them applies pending layout and schema migrations. Even a read-only command or `web serve` triggers those migrations.

Once live state advances, the installed binary is refused on that host. Orbit refuses a breaking migration from a build that is not the installed `orbit` ([upgrades runbook](../runbooks/RB-45-upgrade-refusal-and-recovery.md#a-build-that-is-not-the-installed-orbit)). That guard is a backstop for hosts with an installed binary, not isolation.

Workspace selection also depends on the working directory, not only on `HOME`. Without an explicit `--root`, [`resolve.rs`](../../crates/orbit-runtime/src/base/path/resolve.rs) can select the main checkout's `.orbit/` from a linked worktree or walk up to an ancestor workspace.

Changing `HOME` does not stop linked-worktree discovery. A home under a managed checkout's `.orbit/tmp/` therefore does not isolate commands run inside it.

An explicit `--root` takes precedence over both discovery paths and selects the registry root too. The `qa` wrapper below clears the environment (`env -i`), sets a disposable `HOME`, passes `--root`, and runs from independent Git repositories under `.orbit/tmp/`.

### Set up and run an isolated QA session

Run the commands below as one shell session from the managed checkout. Keep the order of `qa init` and `qa workspace init` intact.

```bash
CHECKOUT="$(git rev-parse --show-toplevel)"
ORBIT_BIN="$CHECKOUT/target/debug/orbit"   # cargo build -p orbit-cli --bin orbit --locked
mkdir -p "$CHECKOUT/.orbit/tmp"
QA_BASE="$(mktemp -d "$CHECKOUT/.orbit/tmp/manual-qa.XXXXXX")"
QA_HOME="$QA_BASE/home"
QA_REPO="$QA_BASE/repo"
QA_CWD="$QA_BASE/cwd"
mkdir -p "$QA_HOME" "$QA_REPO" "$QA_CWD"
qa() { env -i PATH=/usr/bin:/bin HOME="$QA_HOME" "$ORBIT_BIN" --root "$QA_REPO/.orbit" "$@"; }

# Make each scratch directory its own Git repository, so linked-worktree discovery and the
# uninitialized ancestor walk stop there instead of reaching the checkout (ORB-22643).
for dir in "$QA_REPO" "$QA_CWD"; do
  env -i PATH=/usr/bin:/bin HOME="$QA_HOME" git -C "$dir" init -q
done

# Mint the scratch root's machine identity first: `workspace init` does not create one,
# and `host list` and the dashboard's /api/hosts refuse until `orbit init` has run.
# Run it from QA_CWD, outside QA_REPO, so QA_REPO stays free of Orbit state.
(cd "$QA_CWD" && qa init --non-interactive --machine-name manual-qa --task-prefix MQA)

# Initialize the workspace in the scratch repository.
cd "$QA_REPO"
qa workspace init --name manual-qa

# Check all routing before previews or destructive commands.
qa config show --scope global --format json | jq -r '.global_root'
qa config show --format json | jq -r '.global_root, .shared_root, .local_root'
qa workspace show --format json | jq -r '.checkout.repo_root, .checkout.orbit_dir'
qa workspace list --format json
qa host list --format json

# Dashboard QA: serve only the scratch registry, from the scratch repository.
# Run it in the foreground and stop it with Ctrl-C; it must exit before cleanup.
# A script that drives a browser uses the lifecycle below instead.
qa web serve --port 0 --no-open

# Cleanup: once the server has exited, see the managed-lane rule below.
cd "$CHECKOUT"
```

### Verify routing before changing state

Confirm every routing check below before running previews, writes, or `--confirm`. If any check fails or prints another path, stop at once.

| Check command | Expected output |
|---|---|
| `qa config show --scope global --format json \| jq -r '.global_root'` | `$QA_REPO/.orbit`, never `~/.orbit` |
| `qa config show --format json \| jq -r '.global_root, .shared_root, .local_root'` | All three print `$QA_REPO/.orbit` |
| `qa workspace show --format json \| jq -r '.checkout.repo_root, .checkout.orbit_dir'` | Checkout is `$QA_REPO` |
| `qa workspace list --format json` | Only `manual-qa` under `$QA_REPO`; no live workspace identity |
| `qa host list --format json` | Succeeds without missing `[machine]` identity |

Preview any destructive command first, then confirm it with the same `qa …` wrapper. In a cleared environment, the `"no actor identity resolved"` warning is expected and stays out of stderr; it is kept in the JSONL tracing feed (`~/.orbit/state/logs/orbit.jsonl`) and shows on stderr with `RUST_LOG=orbit.core.actor=warn`.

### Why the setup uses `QA_CWD`, `--root` and `.orbit/tmp`

- **`orbit init` mints the machine identity:** It writes `[machine]` to the scratch global `config.toml` (`$QA_REPO/.orbit` under `--root`). `workspace init` does not mint one. Passing `--non-interactive`, `--machine-name`, and `--task-prefix` prevents prompts.
- **Run `qa init` from `QA_CWD`:** Do not run any Orbit command in `QA_REPO` before `workspace init`. Any earlier command writes `.orbit/config.yaml` with a generated workspace identity, causing `workspace init` to refuse with an identity conflict.
- **Keep scratch under `.orbit/tmp/`:** `QA_BASE`, `QA_HOME`, `QA_REPO`, and `QA_CWD` live under `.orbit/tmp/`, the only scratch directory an implement activity allows (never `/tmp`). This also stays outside Bubblewrap's `/tmp` overlay.
- **Pass an explicit path to `mktemp`:** Giving `mktemp -d` the full `.orbit/tmp/...` template keeps an inherited `TMPDIR` from redirecting scratch files elsewhere.
- **Boundary rules on `--root`:** `--root` resolves before discovery, so `qa` uses `$QA_REPO/.orbit` from any directory. `QA_REPO` and `QA_CWD` Git repos stop linked-worktree and uninitialized walks. `RequireInitialized` in [`resolve.rs`](../../crates/orbit-runtime/src/base/path/resolve.rs) still walks past a Git boundary, so un-wrapped commands could reach the checkout's `.orbit/`.

### Check dashboard decision cards

Three gates apply when checking a decision card in the scratch workspace above:

1. **Raising a request requires an identified filer.** `qa decision raise` is refused because `qa` clears identity variables with `env -i` (the CLI has no `model` flag). Set `ORBIT_AGENT_NAME` (or `ORBIT_AGENT_MODEL`) to a canonical agent family inside the cleared environment, and target a human-crew task:

```bash
qa config set --global crews.qa-human.kind human
TASK_ID="$(env -i PATH=/usr/bin:/bin HOME="$QA_HOME" ORBIT_AGENT_NAME=claude "$ORBIT_BIN" \
  --root "$QA_REPO/.orbit" task add --title "Check decision card" \
  --complexity low --crew qa-human --status backlog --json | jq -r '.id')"
env -i PATH=/usr/bin:/bin HOME="$QA_HOME" ORBIT_AGENT_NAME=claude "$ORBIT_BIN" \
  --root "$QA_REPO/.orbit" decision raise --task "$TASK_ID" \
  --question "Proceed?" \
  --options '[{"label":"Yes","consequence":"Proceeds.","recommended":true},{"label":"No","consequence":"Stops."}]' \
  --json
```

   Running the same `decision raise` command without `ORBIT_AGENT_NAME` (or `ORBIT_AGENT_MODEL`) is still refused for lacking an identified filer.

2. **Browser writes require enrolment.** An unenrolled write to the scratch dashboard returns `403 press_token_required`. `qa web open` fails because `web open` accepts `--root` only with `--host`, and before the first server start it fails with `this host has no press key yet`. After `qa web serve` has started on `<port>` (from the `Dashboard listening on http://127.0.0.1:<port>` line, or `$QA_PORT` in the scripted helper below), run `web open` from `$QA_REPO` with the scratch `HOME` and **without `--root`** to print the ticket URL:

```bash
cd "$QA_REPO"
env -i PATH=/usr/bin:/bin HOME="$QA_HOME" "$ORBIT_BIN" web open --no-open --port "$QA_PORT"
```

   Always pass `HOME="$QA_HOME"`, never your real `HOME`: the press key belongs to `$HOME/.orbit/run`.

3. **Applying an operator answer is refused from a confined lane.** Submitting an answer from a confined agent lane fails with `caller_not_allowed` (`Answer this decision from an unconfined operator session.`). Either apply the answer from an unconfined operator session, or have the QA script inject the answer response and report it as simulated.

### Clean up after manual QA

Wait for `web serve` to exit before cleaning up. An operator shell deletes `QA_BASE` with `rm -rf -- "${QA_BASE:?}"`, which removes `QA_REPO` and `QA_CWD` too.

A managed lane must not run `rm -rf`, because its cleanup rules forbid raw removal. `QA_BASE` sits in ignored `.orbit/tmp/`, which the lane clears with the worktree.

## Script dashboard screenshots safely

A script that starts `web serve` for screenshots instead of pressing Ctrl-C must own the exact child process from spawn to exit.

### Own the server process from spawn to exit

Incident F2026-11-362 happened when a harness spawned a detached server, awaited readiness outside `try/finally`, closed the browser before stopping the server, and sent `SIGKILL` without waiting. Two isolated listeners survived with PPID 1.

The scripted recipe keeps `qa`'s cleared environment and explicit `--root`, run from `QA_REPO`, and follows five ownership rules:

| Rule | How the recipe enforces it |
|---|---|
| Arm teardown first | Install the `EXIT` trap before spawn so timeouts, browser errors, `set -e`, `SIGINT`, and `SIGTERM` run teardown |
| Capture `(pid, token)` atomically | Spawn with `exec` so `$!` is the server; defer `INT`/`TERM` until `(pid, token)` exists; verify `/proc/<pid>/stat` field 22 or `ps -o lstart=`; guard `$!` recovery against the caller's inherited `$!` in `( )` |
| Stop server after browser | Run `browser.close()` in `finally`, record any failure, then run `qa_serve_stop`, keeping the first nonzero status |
| Wait for exit | Send `SIGTERM`, poll, escalate to `SIGKILL` on the verified PID, poll again, and fail loudly keeping `SERVER_PID` if it survives |
| Never delete artifacts | Teardown touches only the process; screenshots stay under `QA_BASE` for `orbit.task.artifact` action `put` |

While `SERVER_TOKEN` is still empty, the recorded PID is the script's own unreaped child, so `kill -0` alone identifies it. Never match processes by name pattern, process group, or port owner, and never block on an unbounded `wait`.

### Wait for the Jobs panel to settle

Use the prepared Playwright kit ([browser checks](browser-checks.md#browser-checks-on-a-prepared-host)) and wait for rendered panel content rather than page or network quiescence.

The capture deadline is 20 seconds from Chromium launch, including page creation and evidence writing. Browser cleanup has a separate five-second bound; Node exits after that bound even if Playwright holds open handles, letting server teardown start.

1. Navigate with `waitUntil: "domcontentloaded"` and observe a `200` response from `/api/events/stream`.
2. Wait for `#runs-body` to show `#runs-body .runs-row` (runs in flight) or `#runs-body .empty-state` (idle workspace, where `#runs-count` reads `"nothing in flight"`).
3. Wait for `#runs-count` to leave its placeholders (`-`, `—`) and loading value (`…`).

That sequence proves the Jobs › History request rendered under its default Running filter while the `EventSource` stays open. `browser.close()` runs in `finally`, then `qa_serve_stop` sends `SIGTERM`, waits up to five seconds, escalates to `SIGKILL`, reaps the child, and checks the port closed.

A screenshot from a static fixture that stubs `/api/events/stream` proves only the rendered state. Keep event delivery, reconnect, and resync checks on the real stream.

### Set theme and check workspace status

`browser_shoot` sets neither theme nor workspace status. Configure the theme and verify the workspace before the first navigation.

- **Theme:** `localStorage` key `orbit.dashboard.theme` holds `dark` or `light`; absent or unknown means `dark`. A stored `system` from an earlier build is resolved once, at load, to the `prefers-color-scheme` value and saved as `light` or `dark`. Playwright's `colorScheme` therefore has no effect once `dark` or `light` is saved.

```js
// Right after browser.newPage(...): use 'dark' or 'light'.
await page.addInitScript(() => localStorage.setItem('orbit.dashboard.theme', 'light'));
```

- **Workspace status:** The All workspaces task filter selects only `/api/workspaces` rows whose `status` is `active`; the server reports other rows as `invalid` and the filter lists them as unavailable. An inactive selected workspace renders read-only: Auto-drain shows `Read-only` and its controls report the workspace inactive. Verify the row is `active` before reading a workspace-scoped pane.

#### Scripted dashboard QA: spawn, capture and teardown

Define these helpers once after `qa workspace init`, then run the capture as `bash script.sh` or inside a `( )` subshell.

```bash
# Define once, after `qa workspace init`. Run the capture below as `bash script.sh` or in a ( ) subshell.
QA_LOG="$QA_BASE/serve.log"; SHOTS="$QA_BASE/shots"; mkdir -p "$SHOTS"
SERVE_CMD=(env -i PATH=/usr/bin:/bin HOME="$QA_HOME" "$ORBIT_BIN" --root "$QA_REPO/.orbit" web serve --port 0 --no-open)
SERVER_PID=; SERVER_TOKEN=; QA_PORT=; QA_URL=; QA_DEFERRED_SIGNAL=; QA_STOPPED_PID=; QA_SPAWN_ARMED=; QA_SPAWN_PRIOR=

# Start-time token: the (pid, token) pair identifies one process, so a reused PID never matches.
qa_token() {
  if [ -r "/proc/$1/stat" ]; then sed 's/.*) //' "/proc/$1/stat" 2>/dev/null | cut -d' ' -f20
  else ps -o lstart= -p "$1" 2>/dev/null; fi
}
qa_defer_signal() { QA_DEFERRED_SIGNAL=1; }
qa_alive() {
  [ -n "$SERVER_PID" ] || return 1
  # No token yet: the PID is still our own unreaped child, so it cannot have
  # been reused; existence alone identifies it.
  if [ -z "$SERVER_TOKEN" ]; then kill -0 "$SERVER_PID" 2>/dev/null; return; fi
  [ "$(qa_token "$SERVER_PID")" = "$SERVER_TOKEN" ]
}
qa_wait_gone() {  # bounded poll: $1 = tenths of a second
  for _ in $(seq "$1"); do qa_alive || return 0; sleep 0.1; done; ! qa_alive
}
qa_listening() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

# Spawn: `exec` makes the child the server itself, so $! is its PID.
qa_serve_start() {  # $1 = readiness deadline in seconds
  : >"$QA_LOG"
  # Defer INT/TERM until the (pid, token) pair exists: an exiting handler in
  # this interval would run teardown with no PID, or with a PID and no token.
  QA_DEFERRED_SIGNAL=
  trap qa_defer_signal INT TERM
  # A ( ) subshell inherits the caller's last background PID in $!. Remember it
  # (only while that job is alive, so it cannot be our child) and arm the $!
  # recovery in qa_serve_stop only now: before this point no server exists.
  QA_SPAWN_PRIOR=; if [ -n "${!:-}" ] && kill -0 "$!" 2>/dev/null; then QA_SPAWN_PRIOR="$!"; fi
  QA_SPAWN_ARMED=1
  ( exec "${SERVE_CMD[@]}" ) >"$QA_LOG" 2>&1 </dev/null &
  SERVER_PID=$!
  SERVER_TOKEN="$(qa_token "$SERVER_PID")"
  trap 'exit 143' INT TERM
  if [ -n "$QA_DEFERRED_SIGNAL" ]; then echo "interrupted while capturing the server identity" >&2; return 143; fi
  for _ in $(seq $(($1 * 10))); do
    qa_alive || { echo "server exited before readiness" >&2; return 1; }
    QA_URL="$(sed -n 's/^Dashboard listening on \(http:\/\/[^ ]*\).*/\1/p' "$QA_LOG" | head -n1)"
    [ -n "$QA_URL" ] && { QA_PORT="${QA_URL##*:}"; return 0; }
    sleep 0.1
  done
  echo "no readiness announcement within $1s" >&2; return 1
}

# Teardown: idempotent; signals only the recorded (pid, token); waits for the exit.
qa_serve_stop() {
  local pid="$SERVER_PID" rc=0
  # Interrupted before the assignment above, after the spawn was armed: $! names
  # the spawned child, which is unreaped and identified by existence while it
  # has no token yet. Never adopt the caller's earlier job that a ( ) subshell
  # inherits in $!, nor any $! before the spawn is armed.
  if [ -z "$pid" ] && [ -n "$QA_SPAWN_ARMED" ] && [ -n "${!:-}" ] && [ "${!:-}" != "$QA_SPAWN_PRIOR" ] \
     && [ -z "$SERVER_TOKEN" ] && [ "${!:-}" != "$QA_STOPPED_PID" ]; then pid="$!"; SERVER_PID="$pid"; fi
  [ -n "$pid" ] || return 0
  if qa_alive; then
    kill -TERM "$pid" 2>/dev/null
    if ! qa_wait_gone "${QA_TERM_GRACE:-50}"; then
      echo "server ignored SIGTERM; sending SIGKILL" >&2
      qa_alive && kill -KILL "$pid" 2>/dev/null
      qa_wait_gone 50 || { echo "server $pid survived SIGKILL" >&2; rc=1; }
    fi
  fi
  [ "$rc" -eq 0 ] && { wait "$pid" 2>/dev/null || :; } # reaps it; TERM/KILL wait statuses are expected
  if [ "$rc" -eq 0 ] && qa_alive; then rc=1; fi
  if [ -n "$QA_PORT" ] && qa_listening "$QA_PORT"; then echo "port $QA_PORT still listening" >&2; rc=1; fi
  [ "$rc" -eq 0 ] && { SERVER_PID=; QA_STOPPED_PID="$pid"; }
  return "$rc"
}

browser_shoot() {  # $1 = dashboard URL; $2 = screenshot; $3 = elapsed-time evidence JSON
  . "$ORBIT_BROWSER_KIT_ENV"
  node --input-type=module - "$@" <<'NODE'
import { writeFile } from 'node:fs/promises';
import { writeSync } from 'node:fs';
import { inspect } from 'node:util';
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const [baseUrl, screenshotPath, evidencePath] = process.argv.slice(2);
const started = performance.now();
const deadline = Date.now() + 20_000;
const remaining = () => {
  const ms = deadline - Date.now();
  if (ms <= 0) throw new Error('20-second screenshot deadline expired');
  return ms;
};
let browser;
let streamClosed = false;
let captureTimer;
let cleanupTimer;
const capture = async () => {
  browser = await chromium.launch({ timeout: remaining(), args: ['--no-zygote', '--disable-gpu', '--disable-dev-shm-usage'] });
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const streamPromise = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.pathname === '/api/events/stream' && (response.headers()['content-type'] || '').includes('text/event-stream');
  }, { timeout: remaining() });
  // Attach a rejection handler immediately, including when navigation fails first.
  void streamPromise.catch(() => {});
  await page.goto(`${baseUrl}/#jobs/history`, { waitUntil: 'domcontentloaded', timeout: remaining() });
  const stream = await streamPromise;
  if (stream.status() !== 200) throw new Error(`event stream returned ${stream.status()}`);
  void stream.finished().then(() => { streamClosed = true; }, () => { streamClosed = true; });
  // Settled means rows (runs in flight) or the empty state (an idle workspace):
  // the Running filter renders no .runs-row when nothing is in flight.
  await page.waitForSelector('#runs-body .runs-row, #runs-body .empty-state', { state: 'visible', timeout: remaining() });
  await page.waitForFunction(() => {
    const count = document.querySelector('#runs-count')?.textContent?.trim();
    return Boolean(count && !['-', '—', '…'].includes(count));
  }, undefined, { timeout: remaining() });
  await page.screenshot({ path: screenshotPath, fullPage: false, timeout: remaining() });
  if (streamClosed) throw new Error('dashboard event stream closed before screenshot capture');
  const evidence = {
    url: `${baseUrl}/#jobs/history`,
    readiness: '#runs-body .runs-row or .empty-state visible and #runs-count settled',
    event_stream_url: stream.url(),
    event_stream_status: stream.status(),
    event_stream_content_type: stream.headers()['content-type'],
    event_stream_open_at_screenshot: !streamClosed,
    viewport: { width: 1280, height: 900 },
    screenshot: screenshotPath,
    elapsed_ms: Math.round(performance.now() - started),
    deadline_ms: 20_000,
  };
  await writeFile(evidencePath, `${JSON.stringify(evidence, null, 2)}\n`);
  writeSync(1, `${JSON.stringify(evidence)}\n`);
};
let captureError;
let cleanupError;
try {
  await Promise.race([
    capture(),
    new Promise((_, reject) => {
      captureTimer = setTimeout(() => reject(new Error('20-second screenshot deadline expired')), remaining());
    }),
  ]);
} catch (error) {
  captureError = error;
} finally {
  clearTimeout(captureTimer);
  if (browser) {
    try {
      await Promise.race([
        browser.close(),
        new Promise((_, reject) => {
          cleanupTimer = setTimeout(() => reject(new Error('5-second browser cleanup deadline expired')), 5_000);
        }),
      ]);
    } catch (error) {
      cleanupError = error;
    } finally {
      clearTimeout(cleanupTimer);
    }
  }
}
if (captureError) writeSync(2, `Screenshot capture failed: ${inspect(captureError)}\n`);
if (cleanupError) writeSync(2, `Browser cleanup failed: ${inspect(cleanupError)}\n`);
// Playwright can retain handles after a timeout. Do not let them delay server teardown.
process.exit(captureError || cleanupError ? 1 : 0);
NODE
}

# Capture. The browser helper owns Chromium; the EXIT trap owns the server child.
trap qa_serve_stop EXIT                  # armed before the spawn
trap 'exit 143' INT TERM
cd "$QA_REPO"; rc=0
qa_serve_start 30 || rc=$?                                    # readiness timeout or early exit
if [ "$rc" -eq 0 ]; then
  browser_shoot "$QA_URL" "$SHOTS/jobs-history-running-dark-1280.png" "$QA_BASE/jobs-history-capture.json" || rc=$?
fi
qa_serve_stop || { st=$?; [ "$rc" -ne 0 ] || rc=$st; }
exit "$rc"
```

Calling `qa_serve_stop` before `exit` reports teardown failures in the run status. The `EXIT` trap backs up every earlier exit and becomes a no-op once `SERVER_PID` is cleared. If the script itself receives `SIGKILL`, no trap runs, so check for an orphan afterwards.

### Verify teardown and rehearse failure paths

Verify teardown with exact-child probes that work inside the supported sandbox without `ps`, `pgrep`, `lsof`, or `ss`:

1. Record `pid=$SERVER_PID` and `port=$QA_PORT` before stopping.
2. After stopping, verify `kill -0 "$pid"` fails so no zombie remains.
3. Verify `qa_listening "$port"` fails so the loopback listener is closed.

To rehearse a failure path, swap `SERVE_CMD` or pass a bad flag:

| Failure path | Rehearsal stub |
|---|---|
| Readiness timeout | `(sh -c 'exec sleep 300')` never announces |
| `SIGKILL` escalation | `(sh -c 'trap "" TERM; echo "Dashboard listening on http://127.0.0.1:1"; exec sleep 300')` with `QA_TERM_GRACE=5` |
| Early exit | Pass `--port notaport` |

A Linux rehearsal in a disposable workspace covered success, browser-init failure, browser-close failure, readiness timeout, early exit, a `SIGTERM`-ignoring child, and `SIGTERM` mid-readiness. Every child exited and every listener closed, with captured files intact.

The `dashboard_qa_recipe_reaps_child_when_interrupted_at_identity_boundaries` regression in [`web_serve_shutdown.rs`](../../crates/orbit-cli/tests/process/web_serve_shutdown.rs) drives the extracted recipe deterministically. A Bash `DEBUG` hook with `set -T` sends `SIGTERM` before the spawn, before `SERVER_PID`, and before `SERVER_TOKEN`.

Its normal-path stub binds an ephemeral loopback port, announces it, and stays open until exit, so unrelated local services cannot affect the teardown probe. The capture stub connects to that port and must exit `0` after teardown reaps the child.

For the two post-spawn signals, the stub blocks on a FIFO before publishing its PID while the hook records `$!`. A Linux subreaper parent proves that exact child was reaped.

The parent also tests intentionally unreaped children: a `SIGKILL`ed recipe subshell after a descendant exists, or a runner timeout after the unpublished child is recorded. It then terminates and reaps the owned process group, including a `SIGTERM`-ignoring descendant.

The recipe runs in a `( )` subshell after the caller starts a background job. A `wrapper_stall` case sends `SIGSTOP` to the outer wrapper right after that job starts; the runner timeout reaps the wrapper and caller job so output reaches EOF. The parent asserts that normal paths leave the caller job untouched and the capture directory survives.

<a id="safe-mutable-cli-fixtures"></a>

## Write safe mutable fixtures in tests

Fixtures and manual reproductions that mutate task, run, workspace, or registry state run isolated from the launching process; authorized operator work keeps normal routing. Hand-run QA from a managed lane uses [Run manual QA from a managed lane](#manual-qa-from-a-managed-lane).

### Isolate every CLI and runtime test child

Spawn the CLI as a child with absolute disposable paths, clearing inherited authority before setting `HOME` and `USERPROFILE`:

```rust
use std::path::Path;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;

fn fixture_orbit(work: &Path, home: &Path) -> Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}
```

`clear_inherited_authority` removes managed-run routing, identity, and grant variables, including `ORBIT_WORKER_CONTEXT_REQUIRED`. Pick the shared helper that matches your test layer:

| Test layer | Helper | What it isolates |
|---|---|---|
| CLI command tests | `fixture_orbit` in [`tool_list.rs`](../../crates/orbit-cli/tests/tool/tool_list.rs) | Clears inherited authority and sets disposable `HOME` and `USERPROFILE` |
| Shared CLI family suite | [`isolated_cli_fixture.rs`](../../crates/orbit-cli/tests/support/isolated_cli_fixture.rs) | Supplies a disposable home, registry, and workspace |
| CLI DB or authority tests | [`isolated_test::run_in_child`](../../crates/orbit-cli/tests/support/isolated_test.rs) | Re-executes one test with a private home under `.orbit/tmp/` outside Bubblewrap's `/tmp` overlay; keeps ignored entry points only when parent-selected |
| `orbit-core` libtest fixtures | [`runtime::run_isolated_test`](../../crates/orbit-core/src/runtime/tests/isolation.rs) | Re-executes one exact test in a child with cleared authority and verifies it passed |

### Use `scenario_table!` and covered runtime constructors

Runtime integration permutations use `scenario_table!` in [`scenarios.rs`](../../crates/orbit-core/tests/runtime/scenarios.rs). It re-executes one isolated table with cleared authority, gives each sequential row a fresh `HOME`/cwd, restores its environment, and verifies one passed child.

- Families that install process-wide worker substitutions keep a separate child per row.
- Keep self-reexecuting entry points as standalone tests, because their exact libtest names are part of the protocol.
- Table failures report the original row identity, and sandbox deferrals still reach gate output.
- Each row and child prints its elapsed time. A fixture may copy setup from a per-process template under the [fixture template rules](../design-patterns/test_strategy.md#quality-and-the-400-second-budget).

Shared mutable runtime fixture constructors panic in the libtest parent via `scenarios::require_isolated_mutable_fixture` unless already in a re-executed child. The panic names this rule and directs authors to `dispatch_admission::isolated` or a `scenario_table!` row.

- `dispatch_admission::isolated` ([`dispatch_admission.rs`](../../crates/orbit-core/tests/runtime/dispatch_admission.rs)) sets `ORBIT_TEST_DISPATCH_ADMISSION_CHILD`.
- `scenario_table!` sets `ORBIT_TEST_TASK_FIXTURE_CHILD` and `ORBIT_RUNTIME_SCENARIO_ROW`; a row re-executed with `ORBIT_RUNTIME_SCENARIO_ROW` alone still counts.
- Custom children calling a covered constructor set `ORBIT_TEST_TASK_FIXTURE_CHILD` or `ORBIT_TEST_DISPATCH_ADMISSION_CHILD`.
- Covered constructors: `resident_cycle::fixture`, `recovery_fixture` (`fixture`, `fixture_with_config`, `fixture_with_forge`), `resident_authority::support::runtime_at`, `human_crew_work`'s fixture, decision, script, tag-instruction, external-merge, attention, audit-commit, sandbox-off, and review-gate builders, and `dispatch_admission` (`runtime`, `configured_runtime`, `gap_fit::build`, `submission_notices::throttled_runtime`).
- New mutable setup goes through a covered constructor, or calls `require_isolated_mutable_fixture` before `composition::from_roots`.

### Temp roots, build budgets, and test-wait hooks

Create write-heavy temporary roots with `bulk_write_temp_dir()`. Runtime tables use the host build budget's resolved test-thread count, without a binary-wide serialization group.

Record both wall and summed time under matched host build-budget settings when measuring the binary. Thread-local test-wait hooks restore the previous callback on return or unwind; changing-proc, polling-cadence, and deadline controls keep real system waits.

| Hook | Purpose and production behavior |
|---|---|
| `with_owner_read_retry_wait` | Feature-gated hook in owner-read retry fixtures that runs retries in milliseconds; production keeps 1s and 3s waits |
| `with_pipeline_poll_wait` | Used by outcome fixtures while retaining real elapsed time, deadlines, and child/process transitions |
| `with_host_load_sampling_wait` | Used by immutable proc fixtures only when waiting cannot gain tick data; raw reads, CPU unknowns, and reservations stay real, and native `/proc` keeps the production interval |

### Git checkouts, task batches, and detached workers

Initialize every CLI fixture checkout as its own Git repository before adding tasks or starting runs:

1. Run `git_repo::init(&work)` and `workspace init`.
2. Run `workspace show --format json` read-only and assert `registered: true`.
3. Assert `checkout.repo_root` and `checkout.orbit_dir` equal the canonicalized physical fixture paths.

This catches a fixture routed to an ambient workspace before it mutates anything. Use the shared helpers for Git seeding, task batches, and worker rendezvous:

- **Committed Git fixtures:** Use `git_repo::SeededRepo::new(&work).build()` from [`git_repo.rs`](../../crates/orbit-cli/tests/support/git_repo.rs). It pins `main` and commits a README by default, with `branch`, `readme`, `empty_commit`, `no_commit`, `identity`, and `host_default_branch` options. `git_repo::run` scrubs inherited authority, checks Git commands, and trims stdout.
- **Task lists, search, and rendering:** Use `TestWorkspace` and `seed_tasks` in [`task_workspace.rs`](../../crates/orbit-cli/tests/support/task_workspace.rs). It checks routing and writes batches (with statuses and tags) in one isolated child without spawning `orbit` per record. Use the CLI when creation or tag parsing is under test. Pass a small `--limit` for threshold tests; the default-limit and bare-array JSON test keeps its 60-record batch.
- **Detached workers:** Use [`workflow_gate.rs`](../../crates/orbit-cli/tests/support/workflow_gate.rs) to hold a step at a socket rendezvous via `local_shell`. Wait for readiness, assert wait or detach behavior, release the waiter, and observe the terminal run. Release the waiter after interrupting its worker too; socket and action deadlines bound failures only.

### Containment rules for every mutable fixture

Every state-mutating fixture follows eight containment rules so parallel tests and managed lanes never collide with live checkouts or sibling tests.

#### Give every fixture checkout its own Git repository

Negative controls need their own Git repository too. Root discovery walks past a plain directory or empty `.git`, so a `TMPDIR` inside another checkout (including `.orbit/tmp`) resolves the enclosing Orbit root.

`workspace init` then refuses, or fails on a managed run's read-only `.orbit`. A tmpfs `TMPDIR` outside the checkout avoids this without relaxing the own-repo rule. Never answer that refusal with `--force`.

Ordinary lookup and the plugin's `SessionStart` hook still walk up to any ancestor `.orbit`. A negative control that expects "no workspace above" must verify that precondition and skip if an ancestor exists.

#### Never rely on `export HOME=/tmp/...` alone

A managed child can inherit `ORBIT_MANAGED_RUN_CONTEXT`, `ORBIT_REGISTRY_ROOT`, and `ORBIT_WORKSPACE`, which carry durable authority and override `HOME` discovery. Never run bare mutable CLI commands in a managed worker ([`ambient_authority_isolation.rs`](../../crates/orbit-cli/tests/workspace/ambient_authority_isolation.rs)).

`orbit task add --status backlog` from a managed run is refused when it would write to that run's own registry, so a hand reproduction cannot leave a task for a drain to run. The refusal covers that create only: other commands, and creates without `--status`, still write to the inherited registry. File real findings through `orbit.task.add`; reproduce under a disposable `--root`.

#### A private home does not make the workspace private

The working directory still discovers a workspace by walking up, so a fresh `HOME` run from an uninitialized directory inside a real checkout opens that checkout's `.orbit` under an empty generation authority. A probe like this once advanced a live workspace's layout under live clients.

Composition now refuses a pending layout migration under an authority that does not protect the workspace ([upgrades runbook](../runbooks/RB-45-upgrade-refusal-and-recovery.md#the-authority-that-protects-a-workspace)), but other reads and writes still reach the discovered workspace.

Give every fixture its own initialized repository under its temp root, as `McpWorkspace::init` does. Before running a candidate, assert every authority, workspace, store, and cwd path sits under that temp root and never the real home's `.orbit`.

To test two authorities, use two fixtures like `a_foreign_authority_cannot_migrate_a_discovered_workspace_under_live_clients` in [`upgrade.rs`](../../crates/orbit-cli/tests/mcp/mcp_roundtrip/upgrade.rs). Never aim a candidate at a live checkout, and never delete admission files or layout markers to undo a mistake.

#### Build every CLI fixture Git command with `git_repo::command()`

Use `git_repo::command()` ([`git_repo.rs`](../../crates/orbit-cli/tests/support/git_repo.rs)) for every CLI fixture Git command, reads included, and set another initial branch via a scrubbed `symbolic-ref` before the first commit. Inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, index, or object-directory variables can amend the parent repo or force-push to its origin.

The containment regression (`cargo test -p orbit-cli --test workspace git_fixture_isolation::git_fixtures_preserve_inherited_authority_decoy`) re-executes one fixture with those locators aimed at a decoy sentinel. It exercises setup, commits, refs, status, ignore rules, push, and linked worktrees, then checks the decoy's HEAD, refs, config, index, worktrees, sentinel bytes, and remote refs.

Table rows cover all locators together and `GIT_COMMON_DIR` alone; process-wide scrubbing does not replace the command builder. Each CLI suite runs its ordinary boundary fixtures once without another per-binary wrapper.

#### Use `git_test_support::command()` in core, engine, store, exec and web

Core, engine, exec, and web tests use `tests/support/git.rs::command()`, and store tests use [`tests/store/support/git.rs`](../../crates/orbit-store/tests/store/support/git.rs), exposed as `git_test_support` for every fixture Git command, reads and expected failures included. It calls `orbit_common::test_env::clear_inherited_authority` before deliberate caller settings.

- `orbit-core` also provides a bounded `run` helper for text-output setup, preserving config isolation without production argv admission.
- Calls that exercise a production Git API as the subject still use that API.
- Keep specialized stdin, output, branch, identity, hooks/template, and transport controls at the caller.
- Initial child scrubbing does not replace per-command scrubbing; add deliberate hostile `GIT_*` inputs only after the builder's scrub.

#### Restrict engine Git-publishing fixtures to local `file://` remotes

Engine fixtures that publish Git branches create repositories from scratch, verify the root before writing, and set `GIT_ALLOW_PROTOCOL=file` plus a file-only protocol policy in the child's disposable `HOME/.gitconfig` (the engine's VCS adapter clears `GIT_*` variables while keeping `HOME`).

[`git_fixture.rs`](../../crates/orbit-engine/tests/engine/git_fixture.rs) refuses any effective push URL after rewrites that is not an absolute local path, and fetch failures use local upload-pack programs. Keep that policy when replacing global Git config.

#### Change process-wide state only in a re-executed child

Never mutate process-wide state through a guard in the parallel libtest parent, because a scoped lock does not protect sibling readers. Re-execute the test child and pass tool stub directories via `Command::env("PATH", ...)` as the engine VCS fixtures do.

This applies to forge-outage Git wrappers on `PATH`, tracing's callsite-interest cache in the log-capture fixture, and the Bubblewrap environment and credential-mask fixtures. Those launcher fixtures clear the environment, set a private `HOME` outside `/tmp`, and pass fixture variables on the child command.

#### Wait for detached workflow-dispatch workers to exit

Workflow-dispatch fixtures must wait for every detached worker to reach terminal run history and exit before dropping the temporary home, since submission proves only admission and terminal history can precede final cleanup.

Capture all submitted IDs before asserting, including control-workspace runs, and arm a cleanup guard that releases rendezvous waiters and settles workers on unwinds. Verify expected runs are recorded and any disposable parent registry gains none (as the replica routine and output-goldens task-pilot fixtures do).

### Check secret redaction across sinks

`cargo test -p orbit-cli --test tool plugin_secrets::secret_sinks::seeded_secrets_stay_out` (matching `seeded_secrets_stay_out_of_persistence_logs_and_children` in [`secret_sinks.rs`](../../crates/orbit-cli/tests/support/secret_sinks.rs)) seeds fake provider, SCM, cloud, and database credentials before redactor initialization.

It drives task writes and provider output through the CLI under `sandbox: off`, then checks each sink for leaks: task bundles, audit rows and blobs, run logs, attached diagnostics, dashboard log views, and the provider environment. Raw task attachments keep their byte-preserving contract.

## Run the runtime test suite on Linux, not on a Mac

Don't run Orbit's runtime test suite (`crates/orbit-core/tests/runtime`, `cargo test --test runtime`) on a Mac, neither whole nor in large parts. Its many short-lived temporary workspaces overload macOS's file-event service, `fseventsd`, which can use up the machine's memory. `make ci`, `make test` and `cargo test -p orbit-core` include the suite.

Let hosted CI run the suite, or run it on a Linux host. On a Mac, run a single test by its full name:

```bash
cargo test -p orbit-cli -p orbit-core --test runtime -- --exact <module>::<test>
```
