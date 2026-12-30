# Orbit desktop

A native window for the Orbit dashboard on macOS and Linux, built with [Tauri 2](https://tauri.app).
The app contains no copy of Orbit: it starts the `orbit` you have installed and shows the dashboard
that this `orbit` serves.

## Run, test and build

Linux needs the WebKitGTK development packages:

```bash
sudo apt-get install libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev patchelf
```

Run these from `desktop/`. It is its own Cargo workspace, so the checks at the repository root never
build it.

| Command | What it does |
|---|---|
| `cargo run` | Starts the app against your installed `orbit` |
| `cargo test --locked` | Runs every test |
| `cargo test --locked --no-default-features` | Runs the tests that need no webview packages |
| `cargo tauri build` | Builds the packages into `target/release/bundle/` |

`cargo tauri` comes from `cargo install tauri-cli --version 2.12.3 --locked`.

To change the icon, edit `icons/app-icon.svg`, run `cargo tauri icon icons/app-icon.svg -o icons`,
and delete the Android, iOS and Windows Store files it writes.

## How it works

The app runs `orbit web serve` on a free loopback port and opens the address the server prints. If
the server exits, the app starts it again; quitting the app stops it. The tray icon and the
notifications read the same server every 20 seconds.

The server, the polling and the update installer are a library (`src/lib.rs`), so their tests need no
window.

## Security rules

A change must keep these:

- **Own server only.** The app starts its own server and never attaches to a running one, which could
  belong to another user or show another registry.
- **No commands for the dashboard page.** The dashboard is a remote page to Tauri. Only the bundled
  status page may call the app (`capabilities/status-page.json`). Notifications come from Rust,
  because Tauri's notification plugin would add its calls to every page.
- **No other pages in the window.** Every link that leaves the dashboard opens in the default browser.
- **Verified updates only.** The app checks the signed manifest and the file's SHA-256 against the
  Orbit release keys before it replaces anything, and installs only after you confirm.
  `tauri-plugin-updater` is not used: it trusts one built-in key, with no expiry or revocation.

## Where the rest is

| Subject | Page |
|---|---|
| Install and use the app, tray, notifications, updates, logs | [Use the desktop app](../website/src/content/docs/how-to/desktop.md) |
| Checks, CI and unsigned test packages | [Validate and bundle the desktop app](../docs/development/browser-checks.md#validate-and-bundle-the-desktop-app) |
| Release packages, retries and verifying a download | [Release the desktop app](../docs/runbooks/RB-52-desktop-release.md) |
| Release keys and their rotation | [Rotate or revoke the release signing key](../docs/runbooks/RB-15-release.md#release-signing-key-rotation-and-revocation) |
| How a part behaves in detail | The comment at the top of its file in `src/` |

### One-time setup

The Apple certificate and the six Actions secrets: [Set up Apple signing](../docs/runbooks/RB-52-desktop-release.md#set-up-apple-signing-one-time).
