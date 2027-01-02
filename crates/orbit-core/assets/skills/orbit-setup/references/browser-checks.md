# Browser kit for UI checks

## Contents

- [What workers receive](#what-workers-receive)
- [Launching Chromium in a worker](#launching-chromium-in-a-worker)
- [Which tasks need it](#which-tasks-need-it)
- [Layout and pin](#layout-and-pin)
- [Linux libraries](#linux-libraries)
- [Diagnose](#diagnose)
- [Remove](#remove)

For a host whose workers change web pages (a dashboard, a docs site, any UI)
and must show the rendered result. Orbit gives agents no interactive browser: a
worker scripts headless Chromium through Playwright, serving the page on
loopback, driving and asserting it, and saving screenshots under its worktree's
`.orbit/tmp/` to open and look at.

`.orbit/tmp/` is cleared with the worktree, so a worker whose diff changes
something a user sees hands its screenshots off as task artifacts. Owner mode
attaches each with `orbit.task.artifact` action `put`; a claimed implementer
returns each scratch file in `task_artifacts`, with `path` its stable stored path
and `source_path` its file under `.orbit/tmp/`, for deterministic attachment.

Capture each changed view in every supported theme, at a 375px phone width when
the layout is responsive; use paths such as
`screenshots/<view>-<theme>-<width>.png`, keep each file under the 1 MiB
artifact limit, and list the paths in the handoff. A worker on a host without a
verified kit says so in its handoff instead of claiming visual verification. The
full rule is in the orbit skill's task-execution reference (Screenshots of a UI change).

`orbit config browser-kit` builds the kit once per host. Run it on the host as
the user who runs workers, never inside a worker: on Linux Chromium's system
libraries can need root, which the sandbox forbids (`no new privileges`), and a
per-run download is slow and varies the browser build. Node and npm must already
be on PATH. Chromium is downloaded from Playwright's CDN at install time; Orbit
doesn't bundle it.

```bash
orbit config browser-kit install    # build, upgrade or adopt the kit, then verify it
orbit config browser-kit status     # version, browser revision, libraries, what workers get
orbit config browser-kit verify     # rerun the loopback screenshot smoke test
orbit config browser-kit remove --confirm
```

`orbit workspace init` offers the install when the repository has a web UI (a
root `package.json` declaring a frontend framework/UI dependency, or an HTML
file): it asks at an interactive terminal (unless `--non-interactive`), installs
without asking on `--install-browser-kit`, and otherwise only prints the
command. It never installs on its own.

## What workers receive

Once `verify` passes, every agent's environment gets three variables:

| Variable | Value |
| --- | --- |
| `PLAYWRIGHT_BROWSERS_PATH` | `~/.local/chromium-deps/browsers` |
| `PLAYWRIGHT_MODULE` | the pinned `playwright` package's `index.mjs` |
| `ORBIT_BROWSER_KIT_ENV` | `~/.local/chromium-deps/env.sh` |

A check sources `"$ORBIT_BROWSER_KIT_ENV"` in its shell, then imports `chromium`
from `"$PLAYWRIGHT_MODULE"`. Only that shell gets the kit's unpacked libraries
and fonts; Orbit never puts them on every worker's `LD_LIBRARY_PATH`, where they
could shadow other tools'. Without a verified kit (none installed, never
verified, headless shell missing or no longer executable, or changed since its
last pass), workers get none of the three.

## Launching Chromium in a worker

Inside a worker on Linux, Chromium's own sandbox and zygote cannot start: the
executor sandbox grants no unprivileged user namespaces. That is expected and
not required; the executor sandbox is the containment, so a worker launches
Playwright's default Chromium (sandbox off) with these flags:

```bash
. "$ORBIT_BROWSER_KIT_ENV" && node --input-type=module -e '
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const browser = await chromium.launch({
  args: ["--no-zygote", "--disable-gpu", "--disable-dev-shm-usage"],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
await page.goto("http://127.0.0.1:<port>/");
// The default Rank view; use ".agents-row" for the Implementers table.
await page.waitForSelector(".agents-rank-row");
await page.screenshot({ path: ".orbit/tmp/dashboard.png" });
await browser.close();
'
```

- Keep the default launch; don't set `chromiumSandbox: true`. A sandboxed launch
  fails with `No usable sandbox`, and adding `--no-zygote` to it fails with
  `Zygote cannot be disabled if sandbox is enabled`. Both are expected in a
  worker, not blockers: use the launch above.
- Drive the kit's Playwright, not a system Chromium. A raw `chromium --screenshot`
  without `--no-zygote` produces no output in a worker.
- Don't pass `--virtual-time-budget` to a page that keeps polling: the virtual
  clock never settles (a dashboard polls continuously; a run timed out at
  120 s). Wait for content instead.
- Wait for rendered content, not the static shell: `waitForSelector` on an
  element the page fills from data before the screenshot — `.agents-row` on the
  Implementers table of Analytics › Agents, `.agents-rank-row` on its default
  Rank table. Static elements like `#agents-panel` or a "connecting..." header
  exist before data arrives; a screenshot after only those was blank in an
  earlier run.
- A `lib*.so`, Skia/FontConfig or `Executable doesn't exist` failure is a host
  kit defect, not a sandbox expectation: see Diagnose below.

## Which tasks need it

A task tagged `ui` runs only on a host with a verified kit: a local drain, ship
discovery and `orbit run ship` start it only there, and a pull-drain owner hands
it only to a follower reporting a verified kit. Admission reads the kit every
pass, so a kit installed mid-window counts at the next.

Elsewhere the task stays in `backlog` as `browser_kit_missing`, with the wait
(`waits for a host with the browser kit (ui)`, naming `orbit config browser-kit
install`) in readiness, `orbit run show` and the dashboard Drain card. A kit
installed but not verified, or changed since its last pass, doesn't count. On a
single host without a kit, install it there; until then `orbit doctor` warns
about the waiting tasks. The tag itself: the orbit skill's task-authoring
reference (UI tag).

## Layout and pin

```text
~/.local/chromium-deps/
  env.sh          # what a check sources
  kit/            # npm project holding the pinned playwright and pngjs packages
  browsers/       # chromium_headless_shell-<rev>, ffmpeg-<rev>
  orbit-kit.json  # the last passing verify: Playwright version and revision
  verify/         # the smoke test's screenshot
  root/           # Linux without root only: unpacked libraries and fonts
  debs/           # Linux without root only: the downloaded packages
  fonts.conf      # Linux without root only, when the host has no fonts
  fontconfig-cache/
```

Each Orbit release pins one exact Playwright version, so every host's evidence
comes from the same browser build. `status` shows the pin beside the installed
version; `install` moves the kit to it and deletes old browser revisions. A
hand-built kit at this layout is adopted: satisfied steps are skipped, and an
`env.sh` without Orbit's header line is kept as is.

Both executor sandboxes accept the kit without policy changes: `linux-bwrap` and
macOS `sandbox-exec` allow host reads, network (loopback included) and writes to
`/tmp` and the worktree's `.orbit/tmp/`. `linux-bwrap` gives each run its own
empty `/tmp`, so keep evidence in `.orbit/tmp/`. macOS denies reads of browser
profile directories under `~/Library/Application Support` (Chrome, Chromium,
Brave, Firefox), so the kit stays out of them.

## Linux libraries

macOS supplies Chromium's libraries and fonts. On Linux, `install` checks the
headless shell with `ldd` and closes any gap one of three ways:

- `--with-deps` runs `sudo playwright install-deps chromium` on the host, asking
  for your password and installing the distribution packages system-wide,
  including some only headed Chromium needs.
- Without it, on Debian or Ubuntu, `install` downloads the packages Playwright
  names (`apt-get download`) and unpacks them into `root/` (`dpkg-deb -x`)
  without root. It unpacks only the archive apt would write for each package's
  current version and architecture (`apt-get download --print-uris`), even when
  that file is already in `debs/`; older or other-architecture archives in that
  cache stay on disk, not unpacked.

  When `fc-list` finds no font it also unpacks fontconfig and DejaVu and writes
  `fonts.conf` (a server without fonts crashes Chromium in Skia/FontConfig).
  `env.sh` then exports `LD_LIBRARY_PATH` and `FONTCONFIG_FILE` ahead of the
  Playwright pair.
- Elsewhere it lists the unresolved libraries and the package manager command
  that provides them, and doesn't verify until they resolve.

## Diagnose

`orbit doctor --all` reports the kit in up to four rows. Healthy rows carry no
fix and can appear in the full table; a row with a problem shows its fix as
`Action:`:

- `browser-kit`: missing (informational: many hosts never check UI), at a
  version other than the pin, missing its browser revision or `env.sh`, or not
  verified.
- `browser-kit-libraries`: Linux libraries Chromium cannot resolve.
- `browser-kit-node`: whether `node` is on the login-shell PATH that ends every
  agent's PATH, and on the scheduler service's PATH. A `node` only in your
  interactive shell doesn't reach workers.
- `browser-kit-backlog`: a warning, only while backlog tasks tagged `ui` that
  this host could otherwise start wait on its unverified kit. It names them; a
  task whose `os:` tags exclude this host isn't counted.

`verify` serves a page on loopback, screenshots it into `verify/smoke.png`,
decodes it with the kit's pinned `pngjs` pixel helper and records the pass in
`orbit-kit.json`. Starting verification clears any earlier pass: a timeout,
failed spawn or failed smoke test leaves workers without the kit until
verification succeeds again.

A failed smoke test prints the likely cause: a missing `lib*.so` or a
Skia/FontConfig crash is a library or font gap; `Executable doesn't exist` means
module and browser revision are out of step (`orbit config browser-kit install`
repairs both). A worker check failing this way is the kit's fault, not the code
under test's: record it as host evidence and fix the kit.

A host pass doesn't prove the worker path. The decisive check is a sandboxed
worker run (a disposable task, or the first UI task) that sources
`"$ORBIT_BROWSER_KIT_ENV"`, runs a browser check and attaches its screenshot.

## Remove

`orbit config browser-kit remove --confirm` deletes `~/.local/chromium-deps`;
nothing else on the host refers to it, and workers stop receiving its variables.
Packages `--with-deps` installed system-wide stay.
