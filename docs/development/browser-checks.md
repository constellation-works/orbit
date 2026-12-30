---
type: context
summary: "How to run browser checks on a prepared host, attach UI screenshots, validate the website changelog, probe the MCP Apps prototype, and validate the desktop app."
reader: "a contributor checking UI, website, MCP Apps or desktop app changes"
question: "how do I run browser checks, capture UI screenshots and validate the desktop app?"
created_date: 2026-11-27
---

# Browser checks and the desktop app

Source the host's prepared browser kit (`ORBIT_BROWSER_KIT_ENV`) to run Playwright checks and attach UI screenshots as task artifacts, and validate `desktop/` separately in its own Cargo workspace.

<a id="browser-checks-on-a-prepared-host"></a>

## Run browser checks on a prepared host

Browser checks need Playwright and Chromium, plus Chromium's shared libraries and a font configuration on Linux. A prepared host has a kit at `~/.local/chromium-deps`, built and verified by `orbit config browser-kit install`. Manage it with `status`, `verify` and `remove --confirm` (see the orbit-setup [browser kit reference](../../crates/orbit-core/assets/skills/orbit-setup/references/browser-checks.md)).

Once the kit is verified, every agent receives three environment variables:

| Variable | What it points to |
|---|---|
| `PLAYWRIGHT_BROWSERS_PATH` | The kit's Chromium browsers |
| `PLAYWRIGHT_MODULE` | Playwright's `index.mjs` |
| `ORBIT_BROWSER_KIT_ENV` | The kit's `env.sh`, which on Linux also exports `LD_LIBRARY_PATH` and `FONTCONFIG_FILE` when unpacked |

Source `ORBIT_BROWSER_KIT_ENV` in the shell that runs the check. In a hand-run shell, source `~/.local/chromium-deps/env.sh`:

```bash
. "${ORBIT_BROWSER_KIT_ENV:-$HOME/.local/chromium-deps/env.sh}"
```

`orbit doctor` reports a missing, mismatched or unverified kit, unresolved libraries, and `node` missing from workers' `PATH`.

On a host without a kit, run `orbit config browser-kit install` there rather than installing Playwright into a checkout. `.orbit/tmp/` is cleared, so it holds only a sandboxed run's disposable copy when the kit is absent ([runbook](../runbooks/RB-22-website-validation.md#stage-playwright-and-chromium-without-root)). Skia FontConfig crashes and missing `lib*.so` errors are host evidence, not a failed check.

### Attach screenshots as task artifacts

`.orbit/tmp/` is cleaned with the worktree (the run's checkout), so screenshots kept only there are lost. A task whose diff changes something a user sees — the dashboard, website, docs pages, or desktop app UI — attaches screenshots of each changed view as task artifacts, whether or not it is tagged `ui`:

- Capture every theme the view supports, and a 375px phone width when the layout is responsive.
- Capture a before shot from the base revision when practical and helpful to show the change.
- Attach each screenshot with `orbit.task.artifact` action `put` from `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`) at a stable path such as `screenshots/<view>-<theme>-<width>.png`, and list the paths in the execution summary.
- Keep each file under the 1 MiB artifact limit (`MAX_TASK_ARTIFACT_CONTENT_BYTES`): prefer a viewport capture to a full-page one, or JPEG or WebP when a PNG is too large.

When the host has no browser kit or the view cannot render, say so in the handoff instead of claiming visual verification. A claimed leaf (a task executed on a follower host) attaches the same way; the broker forwards the put to the owner.

<a id="website-changelog-validation"></a>

### Validate the website changelog

After changing the changelog renderer, run `npm ci`, `npm run build` and `npm run check` in `website/`. Serve `website/dist`, then run:

```bash
node website/scripts/check-changelog.mjs \
  "$PLAYWRIGHT_MODULE" http://localhost:4187 .orbit/tmp/changelog-browser
```

The script checks release dates, merged-PR links, version and subsection anchors, keyboard and no-JavaScript disclosure controls, the version badge and future-dated headings. It records heights and screenshots at 1440px and 375px in both themes.

Source `~/.local/chromium-deps/env.sh` for `PLAYWRIGHT_MODULE` and `PLAYWRIGHT_BROWSERS_PATH`. In a restricted executor, keep browser output, screenshots and JSON evidence under `.orbit/tmp/`, and point transient `TMPDIR` at a sandbox-writable tmpfs when available. A minimal Linux runner may also need `FONTCONFIG_FILE` naming a config with local fonts.

<a id="mcp-apps-compatibility-prototype"></a>

## Probe the MCP Apps compatibility prototype

[The isolated reproduction and native desktop probe](../agents/records/qa/mcp-apps-probe.md) covers the Control Center, operator controls, rendered preview, routing boundaries and evidence template. Record automated protocol/bridge results and native desktop results separately.

<a id="desktop-app"></a>

## Validate and bundle the desktop app

`desktop/` is the Tauri shell around the dashboard. It is a separate Cargo workspace with its own `[workspace]` table, not a member of the root workspace. The root workspace gates (`make ci-fast`, `ci-test-affected`, `ci-lint`, `goldens`) never build it.

Desktop uses the root `clippy.toml` and enforces source ordering with `-D warnings`. Run these commands from `desktop/`:

| Command | What it checks |
|---|---|
| `cargo fmt --check` | Formatting |
| `cargo clippy --locked --all-targets -- -D warnings` | Lint across all targets (does not rebuild the executable) |
| `cargo test --locked` | Full desktop test suite, driving the server supervisor against a fake `orbit` without a webview |
| `cargo test --locked --no-default-features --test watcher_notifications` | Polling and notification integration regressions alone, without native webview packages |
| `cargo run` | Launches the app against your installed `orbit`; build first after `cargo clippy` |

[`desktop.yml`](../../.github/workflows/desktop.yml) runs the same checks on Linux, and [`desktop-macos.yml`](../../.github/workflows/desktop-macos.yml) runs them on macOS [when asked](validation-and-ci.md#run-the-mac-checks), including the webview-free watcher regressions. Its separate Linux advisory job checks the committed desktop lockfile without building the native stack.

`desktop.yml` triggers on pushes to `main` and `agent-main` and on pull requests, for changes to `desktop/`, the workflow itself, `clippy.toml`, `rustfmt.toml`, `deny.toml`, the cargo-deny or download wrappers, or the advisory regression, and on manual dispatch. `desktop-macos.yml` triggers only on pull requests (`opened`, `synchronize`, `reopened`) for changes to `desktop/**`, `.github/workflows/desktop-macos.yml`, `clippy.toml` or `rustfmt.toml`, and on manual dispatch; its job runs only when the pull request carries the `mac-ci` label or on manual dispatch. See [Supply-chain](toolchain.md#supply-chain-cargo-deny) for commands and exceptions.

A manual run of `desktop.yml` also bundles the unsigned Linux `.deb` and `.AppImage` packages from the same runners, targets and command as the release's Linux legs. A manual run of `desktop-macos.yml` bundles only the unsigned macOS disk image (`.dmg`). In `release.yml`, fresh tag builds and manual backfills build the desktop bundles at the tag (with macOS signed and notarized when all six Apple secrets are set), while candidate runs prebuild the Linux bundles without signing secrets for the tag push to reuse; `publish-desktop` separately signs `orbit-desktop-checksums.txt` after `publish-release` succeeds (or after `build-desktop` on a backfill) ([Release the desktop app](../runbooks/RB-52-desktop-release.md)).

The security rules are in [`desktop/README.md`](../../desktop/README.md#security-rules).
