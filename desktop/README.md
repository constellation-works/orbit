# Orbit desktop

A native window for the Orbit dashboard, built with [Tauri 2](https://tauri.app) for macOS and Linux.

The app contains no copy of Orbit. When it opens, it starts `orbit web serve` from your installed
`orbit`, then loads the dashboard from that server's loopback address. The UI and API therefore
always match your CLI version. Switching hosts works the same as in the browser, through the
dashboard's own host switcher.

## How it works

- **Server.** The app runs `orbit web serve --port 0 --no-open --operator` with your home directory
  as the working directory. It reads the bound address from each startup line the server prints.
  `--operator` turns on the dashboard's governed controls, as `orbit web connect` does, because an
  app has no terminal to confirm them in.
- **Enrolling the window.** An `--operator` dashboard accepts a write only from an enrolled
  browser. For each address the server announces, the app runs `orbit web open --no-open --port
  <port>`, reads the one-use ticket URL from its output and loads it, so the window can press with
  no added step. If that fails, the window loads the plain address: it reads, and a write names
  the remedy.
- **Finding `orbit`.** Apps started from the Dock or a desktop launcher get a minimal `PATH`. The
  app looks in `ORBIT_BIN` (an explicit path that overrides the search), `$ORBIT_INSTALL_DIR`,
  `~/.orbit/bin`, `PATH`, `~/.cargo/bin`, `~/.local/bin`, npm and nvm global bins,
  `/opt/homebrew/bin`, `/usr/local/bin` and `/usr/bin`. The npm package's `orbit` command is a Node
  launcher, so the app runs the native binary inside the package instead.
- **Restarts.** If the server exits, the window returns to its status page and starts the server
  again. Repeated quick failures back off up to 30 seconds; **Retry** skips the wait.
- **Updates.** After `orbit update`, the server hands over to the new binary in the same process.
  It replays `--port 0`, so the new image can bind a different port; it prints its startup line
  again, and the window loads the new address and stops allowing the old one. If the handover fails
  and the server exits, the restart path above takes over.
- **Quitting.** Quitting the app, or sending it SIGTERM, SIGINT or SIGHUP, stops the server, including
  one that is still starting. The server gets up to 12 seconds to drain before it is killed. On Linux the kernel also stops the
  server if the app crashes. On macOS, a crash that skips Rust's panic hook (a SIGKILL, for example)
  can leave the server running until you stop it yourself.
- **Menu bar and tray.** The icon's menu shows how many drains are running and how many distinct
  task failures were in the last 24 hours, summed across this host and every registered remote host.
  One task's leaf, gate and auto pipeline count once. The number is the distinct failures in the
  newest 200 failed runs fetched per host, not the endpoint's raw run total, so a failure older
  than that page is not included. The menu also lists up to 8 `Failed: <task title>` rows and 8
  `Review: <task title>` rows, newest first. Choosing one opens the dashboard at that run (a
  failure opens the root-cause leaf) or task on its host, even when the window last showed a
  different host. The rest of the menu is **Open Orbit**, **Restart
  Dashboard Server**, **Check for Updates…** (see [Auto-update](#auto-update)), **Launch at Login**
  and **Quit Orbit**. On macOS the counts also appear beside the icon (`▶` drains, `✕` failures),
  and closing the window keeps the app in the menu bar; **Quit Orbit** or ⌘Q ends it. On Linux,
  closing the window quits, because a desktop without an AppIndicator host has no tray to return
  from. Restarting the server reloads the window once the new server is ready.
- **Notifications.** Every 20 seconds the app reads its own server's `api/hosts` without opening a
  probe session, then `/api/fleet/drains`, `/api/job-runs/all?state=failed&since=24h` and
  `/api/tasks/all?status=review` for this host and for each registered remote that the list does not
  already mark unreachable. Remote routes go through `/api/on/<host>/…` and cover every workspace on
  that host. Baseline-red task holds normally come from that workspace's fleet row
  (`baseline_red_hold` with `complete: true`); only when the row does not carry the holds
  complete — an older host with no such field, or a row with `complete: false` — does the tray
  fall back to reading `/api/workflows/auto/readiness?workspace=<id>&limit=500` to find tasks
  held until the base branch passes; these task holds are separate from the fleet's general
  hold labels. The menu's drain
  and failure counts are the sums of the hosts that answered. A host that does not answer is
  unavailable, not zero: the tray does not keep a number that dropped that
  host, and the host's previous runs and review tasks stay remembered, so they are not announced
  again when the host returns. Native notifications cover:

  - A task failure that newly appears, naming the task title (or the job) and workspace. The
    leaf, gate and auto pipeline of one failure notify once; a later run of that same root cause
    does not notify again. Clicking the notification opens the dashboard at the root-cause run.
  - A task that newly appears in review, naming its title and workspace. Clicking it opens the
    dashboard at that task.
  - A drain moving from draining, pulling or winding down to idle (**Drain finished**).
  - A new fleet hold (**Drain held**), naming the hold and workspace.
  - A new task hold caused by a red base (**Task held**), naming the workspace and explaining that
    it waits for the base branch to pass. Internal task identifiers are never displayed.

  When more than one host is registered, the notification names the host too. More than three new
  items of one kind in a poll arrive as one summary, and a click opens the newest item's route.
  Unchanged holds are not announced again;
  a hold that clears and later returns is new. An unavailable workspace or a failed read never
  counts as a drain ending and preserves its previous phases and holds. Its first available read
  establishes a quiet baseline. Readiness reads cover up to 500 backlog tasks; a partial read
  preserves remembered holds for omitted tasks, and holds beyond that window are detected only
  when those tasks enter the window. Review reads follow every cursor page before comparing tasks,
  so older tasks entering review are covered
  even with a large backlog. A failed page leaves the previous complete review baseline intact until
  a successful read. The first read after launch only records what is already there. A workspace
  that comes back after being unavailable does not re-announce its old failures, and a task that
  stayed in review is not announced again either. A task that enters review there after recovery
  still is. A review response that drops a task without naming its workspace unavailable is treated
  as the task leaving review, so its return is announced. A development build (`cargo
  run`) posts notifications as Terminal on macOS, because it has no app bundle of its own.
- **Launch at login.** The menu's checkbox adds or removes a login item: a LaunchAgent on macOS and
  an autostart `.desktop` entry on Linux. It opens the app normally, window included.
- **Logs.** Server output goes to `dashboard-server.log` in the app's log directory, readable only by
  you: `~/Library/Logs/works.constellation.orbit.desktop/` on macOS and
  `~/.local/share/works.constellation.orbit.desktop/logs/` on Linux. The log is truncated on launch
  once it passes 8 MiB.

## Security

The app always starts its own server. It never attaches to whatever already listens on port 7878:
on a shared host that could be another user's process, and a dashboard started with a different
`--root` would show the wrong registry.

The dashboard loads from its own `http://127.0.0.1:<port>` origin, so its Host/Origin checks apply
unchanged. To Tauri the dashboard is a remote origin: no capability grants it a command, and the
app's commands are declared in an app manifest, which puts them under the access-control list.
Only the bundled status page (`capabilities/status-page.json`) can call `status` and `retry`.
No page is granted the autostart or dialog plugin's commands; only the tray menu changes the login
item, and only the update thread opens the install confirmation.
Notifications come from Rust, not from Tauri's notification plugin: that plugin replaces
`window.Notification` in every page, the dashboard included, which would turn the dashboard's own
notification button into IPC calls the dashboard isn't allowed to make. The tray and notifications
read the server with plain loopback GETs; the dashboard page gains nothing. The only other network
traffic is the update check's HTTPS requests to `api.github.com` and `github.com`. The
window navigates only to the status page and the running dashboard. Every other link, including
`target=_blank` links and `window.open`, opens in your default browser.

## Building

The shell is its own Cargo workspace (its `Cargo.toml` has its own `[workspace]` table), not a member of the root one, so `make ci` and the main CI
jobs never build it. [`.github/workflows/desktop.yml`](../.github/workflows/desktop.yml) runs
format, watcher regression tests without the webview stack, Clippy and test checks on macOS and
Linux, plus a separate Linux advisory check of the committed desktop lockfile. It runs when
`desktop/`, the workflow, `deny.toml`, the cargo-deny/download wrappers or the advisory regression
changes. From the repository root, reproduce the advisory check with
`scripts/release/cargo-deny.sh --manifest-path desktop/Cargo.toml --locked check advisories`;
`make audit` covers only the root workspace. The shared
[supply-chain policy](../docs/development/toolchain.md#supply-chain-cargo-deny) records the exact-ID
desktop maintenance exceptions, upstream constraints and re-review ownership.
A manual run of that workflow also uploads unsigned bundles for
testing: a macOS `.dmg`, and the Linux `.deb` and `.AppImage` for x86_64 and arm64 from the
release's own Linux legs (the `ubuntu-22.04` and `ubuntu-22.04-arm` runners, `--target` and
`--locked` flags, and the one-bundle-per-format check), so those legs can be proven before a tag.
Nothing is signed or published. Releases are built separately, as described in
[Releases](#releases).

The server supervisor lives in the `orbit_desktop` library (`src/sidecar.rs`), apart from the
window, so `tests/sidecar_lifecycle.rs` can drive it without a webview. That test binary acts as
its own fake `orbit`: it re-executes itself on a new port in the same process, and the test checks
that the window follows, loading the ticket URL for each new address, and that quitting stops the server. It also quits while a server has just
started and is not yet tracked, and checks that shutdown returns only once that server is gone.
Held drains check that overlapping shutdown callers both wait for the server to be reaped,
and that a server that never finishes draining is killed within the shutdown deadline.
Run it with `cargo test` from `desktop/`, or without the webview stack with
`cargo test --locked --no-default-features --test sidecar_lifecycle`.

Linux needs the WebKitGTK development packages:

```bash
sudo apt-get install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev patchelf
```

The same library holds the dashboard polling (`src/watcher.rs`) and builds without the native
webview stack. From `desktop/`, run the
notification regressions against paginated API-shaped responses with:

```bash
cargo test --locked --no-default-features --test watcher_notifications
```

These tests exercise the same polling and notification decisions as the app, with in-memory
request and notification adapters; they do not display native notifications.

The update installer also builds without the webview stack. On Linux, run its controlled
overlapping-download regressions with
`cargo test --locked --no-default-features --test update_install`.

Run it in development (from `desktop/`):

```bash
cargo run
```

Build packages with the Tauri CLI (`cargo install tauri-cli --version 2.12.3 --locked`):

```bash
cargo tauri build
```

Bundles land in `target/release/bundle/`: `.app` and `.dmg` on macOS, `.deb` and `.AppImage` on
Linux. To regenerate the icons from `icons/app-icon.svg`, run
`cargo tauri icon icons/app-icon.svg -o icons`, then delete the Android, iOS and Windows Store
outputs.

## Releases

A release tag builds the app in [`release.yml`](../.github/workflows/release.yml) and attaches it to
the GitHub Release. The Linux bundles always build. The macOS bundle builds only when all six Apple
secrets from [One-time setup](#one-time-setup) are present. Without them the run names the missing
ones and the release ships the Linux bundles alone, so it never carries an unsigned or
unnotarized macOS app. Setting the repository variable `ORBIT_DESKTOP_RELEASE` to `false` turns the
desktop jobs off. The CLI release is unaffected either way. The release attaches:

| Asset | Platform |
|---|---|
| `orbit-desktop-universal-apple-darwin.dmg` | macOS 11 or later, Apple silicon and Intel. Signed with a Developer ID certificate, notarized, and stapled. |
| `orbit-desktop-x86_64-unknown-linux-gnu.deb` / `.AppImage` | Linux x86_64, glibc 2.35 or later |
| `orbit-desktop-aarch64-unknown-linux-gnu.deb` / `.AppImage` | Linux arm64, glibc 2.35 or later |
| `orbit-desktop-version.txt` | The release's version, which the app's update check reads |
| `orbit-desktop-checksums.txt` / `.sig` | SHA-256 of every desktop asset this release carries, signed with the Orbit release key |

The names don't change between versions, so
`https://github.com/constellation-works/orbit/releases/latest/download/<asset>` always points at
the newest stable build. The desktop jobs run after the CLI's `publish-release` job, so a desktop
failure never holds back a release. Re-run the failed job from Actions once it's fixed;
`publish-desktop` then adds the missing assets. It never overwrites an asset that's already
attached. `desktop/Cargo.toml`'s version must match the tag, and the build fails otherwise.
[RELEASING.md](../RELEASING.md#4-bump-versions) bumps it with the others.

On retry, publication downloads existing assets and hashes those published bytes alongside any
missing local bundles, so a rebuild cannot change what the signed checksums authenticate. The
manifest and signature upload after all bundles and the version file. An interrupted manifest
upload can resume without replacing it; a complete release is verified without uploading again.
If older partial metadata conflicts with the available bundles, publication stops before adding
assets. Fix forward in a new release rather than replacing published files. That includes a release
that shipped Linux-only: its signed manifest can't gain a macOS bundle later, so macOS arrives in
the next release.

Tag pushes, manual backfills, and reruns that publish the same tag attach assets one at a time.
The publisher already uploading finishes; later attempts wait and then follow the same rules. A
full plan that follows a Linux-only manifest stops before uploading the macOS disk image, so the
release keeps no bundle the signed manifest omits. A different tag publishes on its own.

A release that shipped without desktop bundles, such as v0.29.0, can get the missing ones from the
workflow's manual run with the existing tag. It builds the tag's source and attaches under the same
rules. See the [release runbook](../docs/runbooks/RB-15-release.md#desktop-backfill).

To check a download, verify the manifest against the release key, then the files against the
manifest:

```bash
openssl dgst -sha256 -verify release-signing.pub -signature orbit-desktop-checksums.txt.sig orbit-desktop-checksums.txt
shasum -a 256 --check --ignore-missing orbit-desktop-checksums.txt
```

`release-signing.pub` is [`npm/release-signing.pub`](../npm/release-signing.pub) at the release
tag. On macOS, `spctl --assess --type execute --verbose /Applications/Orbit.app` should report
`source=Notarized Developer ID`.

### One-time setup

All of these steps are manual. Nothing in the repository creates or stores these credentials.

1. **Join the Apple Developer Program** (paid yearly) with the account that will own the app. An
   organization enrollment needs a D-U-N-S number and puts the organization's name on the
   signature. An individual enrollment puts the person's name there. Only the team's Account
   Holder can create Developer ID certificates.
2. **Create a Developer ID Application certificate.** Use Xcode → Settings → Accounts → Manage
   Certificates → **+** → *Developer ID Application*, or create one under Certificates on
   developer.apple.com from a Keychain Access signing request. Don't use *Apple Development* or
   *Apple Distribution*: those are for the App Store, and notarization rejects them.
3. **Export the certificate with its private key** from Keychain Access (My Certificates → right-click
   → Export) as a `.p12` with a strong password. Base64-encode it with
   `base64 -i developer-id.p12 | pbcopy`. Delete the `.p12` file once the secret is saved.
4. **Read the signing identity and team ID.** Run `security find-identity -v -p codesigning` to print
   the identity, `Developer ID Application: <name> (<team id>)`. The team ID is the ten
   characters in the parentheses. Membership details on developer.apple.com shows it too.
5. **Create an app-specific password** for the Apple ID at account.apple.com → Sign-In and Security
   → App-Specific Passwords. Notarization signs in with this password, never the account password.
   The Apple ID needs two-factor authentication.
6. **Add six Actions secrets** under Settings → Secrets and variables → Actions:

   | Secret | Value |
   |---|---|
   | `APPLE_CERTIFICATE` | The base64 `.p12` from step 3 |
   | `APPLE_CERTIFICATE_PASSWORD` | The `.p12` export password |
   | `APPLE_SIGNING_IDENTITY` | The full identity string from step 4 |
   | `APPLE_ID` | The Apple ID email that belongs to the team |
   | `APPLE_PASSWORD` | The app-specific password from step 5 |
   | `APPLE_TEAM_ID` | The ten-character team ID |

   The existing `ORBIT_RELEASE_SIGNING_KEY_PEM` secret also signs the desktop manifest. Linux needs
   no other secret.
7. **Check the next release.** No variable is needed. The next release tag checks for all six
   secrets and adds the macOS leg. If any is missing, the run warns and names it, and
   the release ships only the Linux bundles. A release never ships an unsigned app. If the
   repository variable `ORBIT_DESKTOP_RELEASE` is `false`, delete it or set it to `true`; `false`
   turns every desktop job off.

Apple's first notarization of a new app can take hours, which is why the build job allows 180
minutes. Later releases usually finish in minutes. The certificate is valid for five years. When
you renew it, update `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` and
`APPLE_SIGNING_IDENTITY`. If you revoke the app-specific password, notarization fails until you
replace `APPLE_PASSWORD`.

### Auto-update

The app checks for a newer release a minute after launch, then once a day. **Check for Updates…**
in the tray menu checks right away. Many changes don't need a new app, because the dashboard comes
from your `orbit` CLI, which `orbit update` upgrades. The app updates only its own shell.

- **Finding a release.** The app lists the 20 most recent releases of
  `constellation-works/orbit` through the GitHub API. It takes the newest stable release above its
  own version that carries `orbit-desktop-checksums.txt`, its `.sig`, `orbit-desktop-version.txt`
  and this platform's bundle. A release without desktop assets is skipped, not treated as an error.
  That covers releases cut with the desktop jobs off, Linux-only releases on macOS (the app keeps
  looking for an older release with the `.dmg`), releases whose desktop jobs failed, and the
  minutes before `publish-desktop` finishes. Drafts, prereleases and `-rc` tags are never
  offered.
- **Verification.** Before offering anything, the app checks the manifest's signature against the
  Orbit release keys. These are a copy of the trust set in `install.sh`, the npm installer and
  `orbit update`, with the same `not_after` and `revoked_at` records. A revoked or expired key fails
  closed. The signed manifest also lists `orbit-desktop-version.txt`, and that file must name the
  release's own tag. Asset names carry no version, so this check stops an older signed set from
  being passed off as a newer release. The bundle is checked against its signed SHA-256 after it
  downloads, before anything is replaced. Each attempt stages its own file, and only that checked
  file can replace the app or the saved download, so a second copy installing at the same time
  cannot publish an unfinished one.
- **Prompting.** A verified update raises one notification, and the tray item becomes
  **Install Orbit X.Y.Z…**. Choosing it opens a confirmation dialog. Nothing is downloaded or
  installed until you choose **Install**. An unreachable GitHub stays silent unless you asked for
  the check. A manifest that fails verification always notifies, because its assets can't be
  trusted.
- **macOS.** The app mounts the verified `.dmg` read-only and checks the new `Orbit.app` with
  `codesign --verify --deep --strict` against the running app's bundle identifier and Team ID. Its
  `CFBundleShortVersionString` must match the release. The app then copies the new bundle next to
  the current one, swaps the two, and restarts. If the app can't replace itself, it opens the
  verified `.dmg` for you to drag Orbit into Applications. That happens when the folder isn't
  writable, macOS runs the app from a translocated copy or from the disk image, or the running copy
  isn't Developer ID signed.
- **Linux AppImage.** When `$APPIMAGE` is set, the new AppImage replaces the file it names, and the
  app restarts. If that directory isn't writable, the AppImage is saved to Downloads instead.
- **Linux `.deb`.** An apt-installed app can't replace itself without root, and it never asks for
  root. It saves the verified `.deb` to Downloads, opens the folder, and shows the
  `sudo apt install` command.
- **Development builds** (`cargo run`) never check.

The app restarts only after it has quit, so the old and new copies never run side by side.
`ORBIT_RELEASE_TRUSTED_KEYS_FILE` has no effect here. An app started from the Dock or a launcher
doesn't see your shell environment, so the compiled-in trust set is the only one.

Rotating the release key rotates this copy too: it is the fourth trust set in
[docs/runbooks/RB-15-release.md](../docs/runbooks/RB-15-release.md#release-signing-key-rotation-and-revocation),
and `scripts/release/check-installer-pubkey.sh` fails CI when it drifts. An app older than the release that
first ships a successor key reports that key's first update as rejected. Update it by hand once.

[`tauri-plugin-updater`](https://v2.tauri.app/plugin/updater/) isn't used. It verifies only
minisign signatures against a single compiled-in key, which would mean a second private key with no
expiry or revocation record. It would also need a `latest.json` that breaks whenever the newest
release has no desktop assets.

## Not done yet

- A Homebrew cask.
- A monochrome template icon for the macOS menu bar; the tray uses the app icon.
