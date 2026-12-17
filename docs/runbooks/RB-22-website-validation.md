---
id: RB-22-website-validation
type: runbook
summary: Build, preview, and validate Orbit website changes with Playwright inside a job-run sandbox.
reader: "an agent or operator who must show that a website change builds and renders correctly"
question: "how do I build, preview and check the website from inside a job-run sandbox?"
tags: [operations, website, sandbox, playwright, validation]
paths: ["website/**"]
related_features: [orbit-docs]
related_artifacts: ["ORB-11329", "ORB-11379", "F2026-10-688"]
last_validated: 2026-11-14
created_date: 2026-09-05
---

# Validate Website Changes in a Job-Run Sandbox

Set up a scratch directory to collect rendered-page evidence for a website task inside a job-run sandbox, the isolated environment where Orbit runs a task's job ([Prepare a Linux host for sandboxed dispatch](./RB-11-linux-sandbox.md)). Managed agents keep preview and validation in one foreground-owned process; an operator may start a background preview for interactive inspection.

```bash
export REPO="$(git rev-parse --show-toplevel)"
mkdir -p "$REPO/.orbit/tmp"
export SANDBOX_ROOT="$(mktemp -d "$REPO/.orbit/tmp/orbit-website-<task>.XXXXXX")"
export npm_config_cache="$SANDBOX_ROOT/npm-cache"
mkdir -p "$npm_config_cache"
```

`REPO` is the checkout this run executes in. Replace `<task>` with a short unique identifier.

**On this page**

- [Before you start](#before-you-start)
- [Set up Node and npm](#set-up-node-and-npm)
- [Build only, in a scratch copy](#build-only-in-a-scratch-copy)
- [Stage Playwright and Chromium without root](#stage-playwright-and-chromium-without-root)
- [Build, preview and collect evidence](#build-preview-and-collect-evidence)
- [Check regenerated dashboard media](#check-regenerated-dashboard-media)
- [Check inline code layout](#check-inline-code-layout)
- [Verify the public site after publication](#verify-the-public-site-after-publication)
- [Hand off your evidence](#hand-off-your-evidence)
- [Where site content and generated assets come from](#where-site-content-and-generated-assets-come-from)
- [Ask for the libraries in the host image](#ask-for-the-libraries-in-the-host-image)
- [Related references](#related-references)

## Before you start

The build-only procedure needs Node and npm on Linux or macOS. The rootless browser fallback assumes a Debian- or Ubuntu-like host with `node`, `git`, `apt-get`, `dpkg-deb` and `ldd`. Neither needs root.

Keep these under `SANDBOX_ROOT` in `.orbit/tmp/`, the run's git-ignored scratch directory:

- the Playwright package and browser;
- the npm cache;
- downloaded `.deb` files;
- extracted libraries; and
- logs.

`npm ci` for an in-checkout website build or preview populates `website/node_modules`. Record whether that directory existed before the run. Remove it at handoff only when this run created it.

Disposable Playwright packages and browsers stay under `.orbit/tmp/`. A prepared host kit stays outside the checkout and is read-only.

## Set up Node and npm

Do not assume the Node version from another host. Discover the binaries available to this run, and use the npm installation from the same Node toolchain when possible:

```bash
NODE_BIN="$(command -v node)"
NODE_DIR="$(python3 -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).resolve().parent)' "$NODE_BIN")"
if [ -x "$NODE_DIR/npm" ]; then
  NPM_BIN="$NODE_DIR/npm"
else
  NPM_BIN="$(find "$HOME/.nvm/versions/node" -maxdepth 4 -path '*/bin/npm' -print -quit 2>/dev/null || true)"
fi
test -n "$NPM_BIN" && test -x "$NPM_BIN"
export PATH="$(dirname "$NPM_BIN"):$PATH"
command -v node
command -v npm
node --version
npm --version
```

The dispatched shell can start in the repository root even when a previous command changed directories. Use `--prefix` on every npm command so the target is unambiguous. The writable cache is also required, because the sandbox may not permit npm's default `~/.npm/_logs` path:

```bash
npm --prefix "$REPO/website" ci
```

Run preparation in the foreground and check its output and exit status:

```bash
LOG="$SANDBOX_ROOT/npm-ci.log"
if ! npm --prefix "$REPO/website" ci >"$LOG" 2>&1; then
  sed -n '1,160p' "$LOG" >&2
  exit 1
fi
```

<a id="isolated-build-only-sweep"></a>

## Build only, in a scratch copy

For a build-only check, keep dependencies and generated output in a scratch copy. Do not populate the candidate's `website/node_modules`.

1. Set up Node and npm, as above.
2. Copy the website sources, excluding prior build output. Include the repository changelog at the same relative location, because website components import it:

   ```bash
   python3 - "$REPO" "$SANDBOX_ROOT/source" <<'PY'
   import shutil
   import sys
   from pathlib import Path
   repo, staged = map(Path, sys.argv[1:])
   staged.mkdir()
   shutil.copytree(repo / "website", staged / "website",
                   ignore=shutil.ignore_patterns("node_modules", "dist", ".astro"))
   shutil.copyfile(repo / "CHANGELOG.md", staged / "CHANGELOG.md")
   PY
   ```

3. Install the dependencies in the copy:

   ```bash
   npm --prefix "$SANDBOX_ROOT/source/website" ci
   ```

4. Build in the copy:

   ```bash
   npm --prefix "$SANDBOX_ROOT/source/website" run build
   ```

### Let the QA sweep do it

`scripts/qa/qa-full-sweep.sh --website-build --run-commands` performs this procedure automatically. It is part of the [full QA sweep](./RB-14-qa-full-sweep.md). It uses a clean child environment, a private npm cache and a disposable scratch copy.

- It records the `npm ci` command, duration, timeout, `timed_out`, exit code and outcome in the website row's `preparation`. A slow or timed-out install is visible without a separate timing run.
- The row also holds redacted tails of npm's stdout and stderr, and the last progress of npm's debug log.
- Registry URLs, addresses and credential-bearing lines are redacted. Raw install output stays out of the report.
- It then runs the inventory's `npm --prefix website run build` from the staged root.
- Failed dependency preparation makes the row `FAIL` and prevents the build. A completed build earns `PASS`.
- It starts no preview and performs no deployment. Existing candidate dependencies, generated pages and output directories are untouched.

## Stage Playwright and Chromium without root

Prefer the host's [browser kit](../../crates/orbit-core/assets/skills/orbit-setup/references/browser-checks.md):

- In a worker, source `"$ORBIT_BROWSER_KIT_ENV"`. Orbit sets it once `orbit config browser-kit install` has verified the kit.
- By hand, source `~/.local/chromium-deps/env.sh`.

The disposable installation below is the fallback when neither is available.

`playwright install-deps` is not a solution in a job-run sandbox: it installs operating-system packages and therefore needs root. `sudo` cannot elevate when the sandbox has Linux `no-new-privs` enabled. It fails with `The 'no new privileges' flag is set, which prevents sudo from running as root.`

1. Install Playwright and its browser under the scratch root:

   ```bash
   export PLAYWRIGHT_ROOT="$SANDBOX_ROOT/playwright"
   export PLAYWRIGHT_BROWSERS_PATH="$PLAYWRIGHT_ROOT/browsers"
   mkdir -p "$PLAYWRIGHT_ROOT" "$PLAYWRIGHT_BROWSERS_PATH"
   npm --prefix "$PLAYWRIGHT_ROOT" install --no-save playwright
   export PLAYWRIGHT_MODULE="$PLAYWRIGHT_ROOT/node_modules/playwright/index.mjs"
   PLAYWRIGHT="$PLAYWRIGHT_ROOT/node_modules/.bin/playwright"
   test -x "$PLAYWRIGHT"
   "$PLAYWRIGHT" install chromium
   ```

2. The browser download can succeed while Chromium still cannot start, if shared libraries are missing. Find the downloaded `chrome-headless-shell` and inspect all unresolved libraries:

   ```bash
   CHROME="$(find "$PLAYWRIGHT_BROWSERS_PATH" -type f -name chrome-headless-shell -perm -u+x -print -quit)"
   test -n "$CHROME"
   ldd "$CHROME" | grep 'not found' || true
   ```

3. Resolve the package names on the actual host. Names have release-specific suffixes (`-t64` on newer Ubuntu), so do not copy a fixed package list:

   ```bash
   apt-cache policy \
     libatk1.0-0 libatk1.0-0t64 \
     libatk-bridge2.0-0 libatk-bridge2.0-0t64 \
     libatspi2.0-0 libatspi2.0-0t64 \
     libgtk-3-0 libgtk-3-0t64 libxcomposite1
   ```

4. Select the available package for each library that `ldd` reported. Download the packages as an unprivileged user, and unpack them into a temporary prefix. Replace each `<package-for-…>` with that package. `apt-get download` writes files where it is run and does not install them system-wide:

   ```bash
   export DEB_ROOT="$SANDBOX_ROOT/debs"
   export LIB_ROOT="$SANDBOX_ROOT/libs"
   mkdir -p "$DEB_ROOT" "$LIB_ROOT"
   cd "$DEB_ROOT"
   apt-get download <package-for-libatk> <package-for-libatk-bridge> <package-for-libatspi> <package-for-libgtk> <package-for-libxcomposite>
   for deb in ./*.deb; do
     dpkg-deb -x "$deb" "$LIB_ROOT"
   done
   export LD_LIBRARY_PATH="$LIB_ROOT/usr/lib/x86_64-linux-gnu:$LIB_ROOT/lib/x86_64-linux-gnu:${LD_LIBRARY_PATH:-}"
   ```

5. Run `ldd "$CHROME" | grep 'not found'` again after every package batch. Repeat the download, unpack and `LD_LIBRARY_PATH` update until it prints nothing. The initial launch error often names only the first missing library.

If the host uses a different architecture, replace the library directory with the directory shown by `find "$LIB_ROOT" -type d -name '*linux-gnu*'`.

On the affected Ubuntu host, the existing image provided `libnss3`, `libcups`, `libgbm` and `libpango`. Five runtime libraries, including GTK, ATK, X11 and audio libraries, were absent.

## Build, preview and collect evidence

Build before previewing. The managed-agent route uses Astro's public JavaScript `preview()` API from the installed `astro` package. It serves the already-built `dist/`, and the same foreground Node process owns both the server and the checks. Its `finally` block stops the server whether a check passes or throws.

Do not use `--background` for managed-agent validation.

The API does not run npm's `prepreview` hook. `npm run build` runs the matching `prebuild` cleanup first. The current lockfile resolves Astro 7.4.12. `preview()` is exported from the package root and returns a public server object with the bound `port` and `stop()`.

Run the smoke check in one command. It serves only on `127.0.0.1`, checks the selected routes at desktop and mobile widths, and stops preview even if Chromium cannot launch or a check fails:

```bash
npm --prefix "$REPO/website" run build
export PREVIEW_PORT=4321
export PREVIEW_URL="http://127.0.0.1:$PREVIEW_PORT"
PAGES=(/ /getting-started/install/ /getting-started/first-task/ /reference/cli/)
run_foreground_preview_check() {
  local mode="$1"
  shift
  (cd "$REPO/website" && ASTRO_TELEMETRY_DISABLED=1 node --input-type=module - \
    "$PLAYWRIGHT_MODULE" "$REPO" "$PREVIEW_PORT" "$mode" "$@" <<'NODE'
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { preview } from 'astro';

const [playwrightEntry, repoRoot, portText, mode, ...args] = process.argv.slice(2);
const port = Number(portText);
const server = await preview({
  root: process.cwd(),
  server: { host: '127.0.0.1', port, open: false },
});
let browser;
try {
  if (server.port !== port) {
    throw new Error(`PREVIEW_PORT ${port} is in use; Astro bound ${server.port}. Free that port or choose another.`);
  }
  const baseUrl = `http://127.0.0.1:${server.port}`;
  if (mode === 'command') {
    const [command, ...commandArgs] = args;
    if (!command) throw new Error('missing validation command');
    const child = spawn(command, commandArgs, {
      cwd: repoRoot,
      detached: false,
      stdio: 'inherit',
    });
    const [code, signal] = await once(child, 'close');
    if (code !== 0) throw new Error(`validation exited ${code ?? signal}`);
  } else if (mode === 'smoke') {
    const pages = args;
    const { chromium } = await import(`file://${playwrightEntry}`);
    browser = await chromium.launch({ headless: true });
    const failures = [];
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await browser.newPage({ viewport });
      page.on('console', message => console.log(JSON.stringify({ type: 'console', viewport, level: message.type(), text: message.text() })));
      page.on('pageerror', error => failures.push({ type: 'pageerror', viewport, text: error.message }));
      for (const route of pages) {
        const response = await page.goto(`${baseUrl}${route}`, { waitUntil: 'networkidle' });
        const result = await page.evaluate(() => ({
          h1: document.querySelector('h1')?.textContent?.trim() ?? null,
          textLength: document.body.innerText.length,
          scrollWidth: document.documentElement.scrollWidth,
          viewportWidth: window.innerWidth,
        }));
        console.log(JSON.stringify({ viewport, route, status: response?.status() ?? null, ...result }));
        if (!response || response.status() >= 400 || result.scrollWidth > result.viewportWidth) {
          failures.push({ type: 'page-check', viewport, route, status: response?.status(), ...result });
        }
      }
      await page.close();
    }
    if (failures.length) throw new Error(JSON.stringify({ failures }, null, 2));
  } else throw new Error(`unknown validation mode: ${mode}`);
} finally {
  try {
    if (browser) await browser.close();
  } finally {
    await server.stop();
  }
}
NODE
  )
}
run_foreground_preview_check smoke "${PAGES[@]}"
```

The smoke check records HTTP status, heading, rendered text length, console and page errors, and horizontal overflow at 1440 × 900 and 390 × 844. Extend `PAGES` with the routes the task changed.

Keep this shell session open. You use `run_foreground_preview_check` for the task-specific browser scripts below.

- In `command` mode the wrapper waits for the child in the foreground, inside the `try`. A nonzero exit or spawn error still reaches `finally` and stops Astro.
- The child is not detached and must not start its own preview.
- If Astro binds a port other than `PREVIEW_PORT`, which happens when that port is already in use, the wrapper throws before any check runs. `finally` stops the server it started.
- A command check therefore receives `$PREVIEW_URL` only for the server this run owns.

### Capture a docs route outside `views.toml` in both themes

`website/visual/views.toml` covers only `/`, `/changelog`, `/tasks`, and `/security`. When the task changed any other docs route, capture that route manually through the foreground preview above. Keep using the `npm_config_cache` under `SANDBOX_ROOT` from setup and the prepared browser kit (`$ORBIT_BROWSER_KIT_ENV`, or `~/.local/chromium-deps/env.sh` by hand) with `PLAYWRIGHT_MODULE`. Install nothing globally.

Why color-scheme emulation alone stays light: the inline script in [`ThemeProvider.astro`](../../website/src/component/ThemeProvider.astro) runs before first paint, reads only the `orbit-theme-choice` key from `localStorage`, and applies `dark` only when that stored value is exactly `dark`, otherwise `light`. It never consults `prefers-color-scheme`, so emulating a dark color scheme without the stored choice still renders the light default. The existing checker proves the pairing: [`check-inline-code.mjs`](../../website/scripts/check-inline-code.mjs) calls `page.addInitScript` to write `orbit-theme-choice` before load and then asserts `html[data-theme]` equals the requested theme.

Run the capture in `command` mode so the same foreground Node process owns both the preview server and Chromium, and its `finally` block stops Astro even when Chromium cannot launch. Do not start a background preview for this. For each theme, set the stored choice for the preview origin before navigation, verify the effective document theme, and only then screenshot at both responsive widths:

```bash
ROUTE=/reference/cli/  # the docs route this task changed
EVIDENCE_DIR="$SANDBOX_ROOT/docs-theme-captures"
mkdir -p "$EVIDENCE_DIR"
# Write the capture script to a file: run_foreground_preview_check feeds its
# own wrapper to `node --input-type=module -` via stdin and spawns the child
# with inherited stdin, so a nested `node --input-type=module - <<'NODE'`
# child would inherit an already-at-EOF stdin and exit 0 without running.
CAPTURE_SCRIPT="$EVIDENCE_DIR/capture-docs-route.mjs"
cat >"$CAPTURE_SCRIPT" <<'NODE'
import assert from 'node:assert/strict';

const [playwrightEntry, baseUrl, route, evidenceDir] = process.argv.slice(2);
const { chromium } = await import(`file://${playwrightEntry}`);
const browser = await chromium.launch({ headless: true });
try {
  for (const theme of ['dark', 'light']) {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const page = await browser.newPage({ viewport, colorScheme: theme });
      // The stored choice is what the provider reads; the colorScheme
      // option alone does not switch the document theme.
      await page.addInitScript((value) => localStorage.setItem('orbit-theme-choice', value), theme);
      const response = await page.goto(new URL(route, baseUrl).href, { waitUntil: 'networkidle' });
      assert.equal(response?.status(), 200, `Route ${route} must load`);
      const applied = await page.evaluate(() => document.documentElement.dataset.theme);
      assert.equal(applied, theme, `Stored choice ${theme} must apply as document theme before capture`);
      await page.screenshot({ path: `${evidenceDir}/${theme}-${viewport.width}x${viewport.height}.png` });
      await page.close();
    }
  }
} finally {
  await browser.close();
}
NODE
run_foreground_preview_check command node "$CAPTURE_SCRIPT" \
  "$PLAYWRIGHT_MODULE" "$PREVIEW_URL" "$ROUTE" "$EVIDENCE_DIR"
```

The second pass writes `light` over the same origin, which resets the dark choice; the `data-theme` assertion before each screenshot proves which theme the pixels show. Save the PNGs under `SANDBOX_ROOT` and attach the retained captures with the route, both viewports, and the observed `data-theme` readings. Do not copy logs or images into the worktree.

If `chromium.launch()` fails on the host, treat it as environment evidence: retain the exact launch error plus the `ldd ... | grep 'not found'` output and the host package candidates, and report them at handoff. Do not work around a launch failure with `--no-sandbox`, `--disable-sandbox`, or `--disable-setuid-sandbox`, and do not install system packages with root/`sudo` or tools with `npm install -g`.

### Preview in the background (operators only)

Operators doing interactive inspection may use the background CLI flow instead. Keep it separate from a managed-agent validation run:

```bash
npm --prefix "$REPO/website" run build
export PREVIEW_PORT=4321
npm --prefix "$REPO/website" run preview -- --background --host 127.0.0.1 --port "$PREVIEW_PORT" \
  >"$SANDBOX_ROOT/astro-preview.log" 2>&1
export PREVIEW_URL="http://127.0.0.1:$PREVIEW_PORT"
curl --fail --silent --show-error "$PREVIEW_URL/" >/dev/null
```

### Check search and navigation changes

For changes involving search or navigation, add checks for the live Pagefind UI and the documentation journeys the change affects. For example:

1. Enter a query in the search control, and assert that a result is visible.
2. Click the links for the relevant getting-started or how-to journey, and assert that each destination response is below 400.

Save the command output with the job evidence. The foreground API flow has no separate preview log. When an operator uses the background flow, save its preview log too. Do not copy logs into the worktree.

### Validate `security.txt` changes

Validate both the source and the generated static asset. Two rules limit the second:

- Run the generated-asset check only from an authorized operator or validator surface with explicit access to `website/dist/`. If the current agent lacks that access, record this validation leg as blocked/not-run, and record the required authorized follow-up.
- Claude's committed `.claude/settings.json` permissions deny `Read(./website/dist/**)`. The same deny applies when `grep` or `rg` is invoked through the Claude shell. After that denial, do not inspect generated files under `website/dist/` with Read, `grep`, `rg`, another executable, a copy, or a wrapper.

A repository validator is not automatically authorized to access a denied path. Use it only from a genuinely authorized operator or validator surface. If no such surface is available, leave this validation leg blocked/not-run, and record the required authorized follow-up. Do not broaden the committed permission or substitute a different executable to bypass it.

```bash
npm --prefix "$REPO/website" run validate:security-txt -- public/.well-known/security.txt
# Run this generated-asset check only on the authorized surface described above.
npm --prefix "$REPO/website" run validate:security-txt -- dist/.well-known/security.txt
```

The published `/.well-known/security.txt` is the canonical security-reporting document. Its `Contact` points to GitHub's private vulnerability-reporting form, matching [SECURITY.md](../../SECURITY.md), and its `Policy` points to that policy.

The validator rejects:

- missing or malformed RFC 9116 fields;
- an invalid or expired `Expires`;
- non-HTTPS `Contact` or `Policy` URIs;
- an incorrect `Canonical`;
- invalid UTF-8; and
- HTML fallback content.

The Orbit maintainers own renewal. Review the file before its `Expires` timestamp, and renew it annually. A local build proves only that the asset is packaged. It does not prove public publication.

### Stop the background preview (operators only)

Stop the background server after inspection. Do this only for an operator-owned interactive preview:

```bash
(cd "$REPO/website" && node node_modules/astro/bin/astro.mjs preview stop)
```

Managed-agent validation stops through the foreground wrapper's `finally` block. Do not run the CLI stop command for that route.

## Check regenerated dashboard media

When regenerating public dashboard media, inspect decoded pixels. Do not search the binary files or pin prose in a test.

### Decode the tour video

The site serves the v4 tour, 1320 × 1100 and about 49 seconds. Its chapter boundaries are in its source video project, not in this repository. The earlier dated v3 tour had six chapters over 39.8 seconds at 1320 × 1100, with boundaries at 0, 6.4, 13.2, 19.4, 26.2 and 32.8 seconds.

1. Decode a frame within each chapter.
2. Decode a frame on both sides of every cut.
3. Decode the pans and the final loop cross-fade.
4. In Chromium, seek with `requestVideoFrameCallback` and record `mediaTime`. The evidence then identifies the decoded frame, not the requested seek.

### Remove production identifiers

Inspect these surfaces:

- task list rows;
- the Drain dock;
- address bars;
- run headers;
- routine last-run links;
- auto-task last-minted links;
- the slowest-runs list; and
- the codebase view's regressed tasks.

Production task, friction and run identifiers must be omitted or replaced with demo labels before encoding. Sanitize the source screenshots before the camera pans, so the replacements stay aligned through the whole tour.

Check the run-detail PNG separately, including its header and Task field. Preserve readable UI, chapter captions, dated counts and the capture date.

### Check the pages that show the media

On `/` and `/getting-started/first-task/`, check 1440 × 900 and 390 × 844 viewports for:

- successful media responses;
- loaded image dimensions; and
- no page overflow.

On the homepage, also check that:

- the video decodes at 1320 × 1100, its poster loads, and ordinary playback advances;
- a fresh browser context with `reducedMotion: "reduce"` keeps the video paused at time zero, with a loaded poster; and
- switching an ordinary context to reduced motion pauses playback without advancing it.

Save the screenshots, decoded frame timestamps and browser measurements with the task evidence. Do not publish or access a live dashboard as part of this local regression check.

## Check inline code layout

Run this built-site leg only from a genuinely authorized operator or validator surface with explicit access to `website/dist/`. The checker discovers routes by reading the built output: `htmlRoutes()` in `website/scripts/check-inline-code.mjs` reads `../dist/`. Route discovery and the browser check both need that access.

A repository validator is not automatically authorized to access a denied path. The denied-read refusal in [Validate `security.txt` changes](#validate-securitytxt-changes) applies here. After a denial, do not inspect `website/dist/` with Read, `grep`, `rg`, another executable, a copy, or a wrapper. Do not broaden the committed permission to bypass it.

On an authorized surface, run `npm run check` and `npm run build`. Then run this browser regression check through the foreground wrapper above:

- It keeps the built `dist/` served on loopback at `PREVIEW_PORT` until the checker exits.
- It refuses to start if that port is taken. Free the port or choose another. Never share or reuse a server this run does not own.
- The staged Playwright package from [Stage Playwright and Chromium without root](#stage-playwright-and-chromium-without-root) satisfies the browser requirement.

```bash
run_foreground_preview_check command node "$REPO/website/scripts/check-inline-code.mjs" \
  "$PLAYWRIGHT_MODULE" "$PREVIEW_URL" .orbit/tmp/inline-code-browser
```

### What the check covers

The script discovers every built HTML page and checks 375, 768, 1024, 1280 and 1440px in both site themes, with web fonts loaded. It saves measurements and failure screenshots in the evidence directory.

- It also checks `/reference/config/` at 320, 1152 and 1920px in both themes: code clipping, delimiter-only line breaks, single-line desktop keys, and table and page width.
- On `/reference/cli/`, it checks every table for code clipping, preserved copy text, and first-line alignment between the command or option and its description.
- It opens disclosures, and measures glyph line breaks and code and container bounds.
- It checks that `.`, `,`, `;`, `:` or `)` after a code stays on the code's last line.
- It checks that links containing only code keep their underline (painted, for the known links at 1280px).
- It checks mobile page overflow.
- It verifies the agents provider table's width and borders.

### When you cannot read `website/dist/`

When access is denied or otherwise unavailable, leave this leg blocked/not-run. Record:

- the denied path;
- the command not run; and
- this section, as the source-based reference for what the check would have covered.

Then record the required authorized follow-up: a re-run of this check from an authorized operator or validator surface with explicit `website/dist/` access. Do not substitute a scratch fixture, a copied tree, or another executable as built-site evidence.

### After changing a Markdown plugin

Run this in `website/` before rebuilding. It clears Astro's cached rendered content:

```bash
ASTRO_TELEMETRY_DISABLED=1 npm exec -- astro sync --force
```

### How inline code wraps

- Inline commands wrap at spaces and after `/`, `.` or `=`. Flags and identifiers stay intact regardless of length. A single token wider than its container gets local horizontal scrolling.
- The shared Markdown transform also handles raw HTML code examples, preserves their selectable text, and leaves `pre` blocks alone.
- It wraps each inline code in a `nowrap` box, so punctuation after it cannot start a line. The stylesheet leaves room for that punctuation, and repeats the link underline on code inside links.
- CLI reference tables keep code fully visible in both columns instead, with additional breaks after `_`, `|`, `:` and internal hyphens for long identifiers and flags. The leading `--` stays attached to its flag name.
- That exception is scoped to the CLI reference. Other pages keep the shared wrapping policy.

## Verify the public site after publication

The maintainer deploys `orbit-cli.com` manually. The repository contains the source, the static build and the validation procedures, but no GitHub Actions publication path.

Do not dispatch or recreate a website deployment workflow. Run the local checks above, and provide the resulting `website/dist/` output to the maintainer. Keep hosting, Cloudflare account access and DNS changes outside this repository task.

After the maintainer publishes, verify the public result independently:

1. Open `https://orbit-cli.com/`, the delivery-mode table, and `https://orbit-cli.com/getting-started/install/`. Confirm each returns a successful response and the expected rendered content.
2. Fetch `https://orbit-cli.com/deployment.json` only when the maintainer's deployment process intentionally provides that provenance file. Compare its revision with the source revision being published.
3. Check the canonical security document, then run the validator on the saved body:

   ```bash
   curl --fail --show-error --silent --dump-header "$SANDBOX_ROOT/security-txt.headers" \
     --output "$SANDBOX_ROOT/security.txt" https://orbit-cli.com/.well-known/security.txt
   grep -Eiq '^content-type:[[:space:]]*text/plain[[:space:]]*(;.*)?$' "$SANDBOX_ROOT/security-txt.headers"
   npm --prefix "$REPO/website" run validate:security-txt -- "$SANDBOX_ROOT/security.txt"
   ```

The header check accepts `text/plain` in any case, with or without parameters such as `charset=utf-8`, and with CRLF or LF line endings. It rejects `text/html` and `text/plainx`.

Then rerun the security scan.

A 404, HTML response, stale `Expires`, failed HSTS check, or missing redirect is evidence that the maintainer's external publication or hosting configuration needs attention. Do not treat the local `dist/` check as public deployment evidence.

### What the response headers should be

The static `website/public/_headers` file is the sole repository-owned response-header policy. Cloudflare Pages copies it to the static-output root.

| Header | Value | Applies to |
|---|---|---|
| `Strict-Transport-Security` | `max-age=31536000` | Every HTTPS route, including static error responses |
| `X-Content-Type-Options` | `nosniff` | Every route |
| `Referrer-Policy` | `strict-origin-when-cross-origin` | Every route |
| `X-Frame-Options` | `DENY` | Every route |
| `Permissions-Policy` | A restrictive policy | Every route |
| `Cache-Control` | One-year `immutable` | `/_astro/*`, the content-hashed build assets |

- The one-year max-age intentionally does not use `includeSubDomains` or `preload`. The repository has not established that every subdomain is HTTPS-ready and under compatible operational ownership.
- The file sets no `Content-Security-Policy`. Pages carry small inline scripts, so a CSP would need hashes or nonces first.
- HTTP redirect behavior belongs to the externally managed Cloudflare zone, not the Pages artifact. A failed redirect check is an external-zone issue. It is not a reason to add a second redirect mechanism to the site.

## Hand off your evidence

Disposable Playwright, Chromium, npm's cache, downloaded packages, extracted libraries, logs and validation scripts stay under `SANDBOX_ROOT` in `.orbit/tmp/`. Attach retained evidence from there. The host kit remains read-only. The build-only sweep removes its disposable source copy after capturing the report.

Before handoff, confirm the worktree contains only the intended website changes. Then report these in the task execution summary:

- the preview URL and routes;
- the viewport results;
- the browser launch result; and
- any console or page errors.

If Chromium still fails, retain the exact `ldd ... | grep 'not found'` output and the host package candidates for escalation.

## Where site content and generated assets come from

Pages are authored by hand under `website/src/content/docs/`. Three route groups live under `website/src/pages/`:

- `/changelog/` renders the repository's tracked `CHANGELOG.md`, so the site never carries a drifting copy.
- `/tasks/` is the landing for the task links Orbit mints into pull requests. `website/public/_redirects` sends `/tasks/<id>` there.
- `/security/` renders published advisories fetched from GitHub at build time. The advisory loader falls back to its fetch-generated snapshot when the API is unavailable. See `website/README.md` for the policy.

Besides the static pages, the build writes a derived Pagefind search index (`pagefind: true` in `astro.config.mjs`). The security routes and Atom feed therefore depend on the live advisory response or that generated snapshot, alongside the tracked sources.

Before website commands run, a cleanup hook removes the retired generated `website/src/content/docs/metrics/` directory left by older checkouts. Do not author pages in that reserved directory. The hook does not generate content.

`website/public/robots.txt` allows all crawlers and points at the sitemap index Astro generates from the `site` URL.

The social-preview image is `website/public/og-image.png` (1200x630). Most platforms do not render SVG previews, so `website/public/og-image.svg` is kept beside it as the source.

These files are generated outside this repository. Change their generators there, not the files:

- `og-image.*`;
- the logo SVGs in `website/src/assets/orbit-logo-*.svg`; and
- `website/public/favicon.svg`.

The dashboard screenshots in `website/src/assets/dashboard/` are captured from a live dashboard by [`website/scripts/dashboard-shots/`](../../website/scripts/dashboard-shots/README.md). Rerun it when the dashboard changes.

## Ask for the libraries in the host image

Pre-stage the missing GTK, ATK and X11 libraries in the job-run host image. That is more reliable and faster than downloading and unpacking `.deb` files for every run.

Host provisioning is out of repository scope for this runbook. Coordinate it with the sandbox image owner. Do not add privileged installation commands here.

## Related references

- [Runbook conventions](./CONVENTIONS.md)
- [Prepare a Linux host for sandboxed dispatch](./RB-11-linux-sandbox.md)
- [Orbit website README](../../website/README.md)
