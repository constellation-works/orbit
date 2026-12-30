---
id: RB-52-desktop-release
type: runbook
summary: Release the desktop app's packages, retry a failed publication, verify a download, and set up Apple signing.
reader: "a maintainer releasing the desktop app, or the holder of its Apple developer account"
question: "how do I release the desktop app, retry its publication and set up Apple signing?"
tags: [operations, release, desktop, signing]
paths: [".github/workflows/release.yml", "desktop/**"]
created_date: 2026-12-29
---

# Release the desktop app

On a fresh tag build, `build-desktop` builds the app at the tag and `publish-desktop` attaches its packages after `publish-release` creates the GitHub Release. When reusing a release candidate, the candidate run already built the Linux packages (without signing secrets); the tag push skips `build-desktop`, stages those bundles in `prepare-release`, and attaches them in `publish-desktop` after `publish-release` succeeds. On a manual backfill, `plan` runs first, then `desktop-preflight`, `build-desktop` (at the tag) and `publish-desktop` against an existing release with no CLI jobs. In all three paths, `publish-desktop` separately writes `orbit-desktop-version.txt` and signs `orbit-desktop-checksums.txt`. Use this page to see what a release carries, to retry a failed publication, and to set up Apple signing once. [RB-15](./RB-15-release.md) covers the rest of the release.

## What a release carries

| Asset | For |
|---|---|
| `orbit-desktop-universal-apple-darwin.dmg` | macOS 11 or later, Apple silicon and Intel; signed and notarized |
| `orbit-desktop-x86_64-unknown-linux-gnu.deb`, `.AppImage` | Linux x86_64, glibc 2.35 or later |
| `orbit-desktop-aarch64-unknown-linux-gnu.deb`, `.AppImage` | Linux arm64, glibc 2.35 or later |
| `orbit-desktop-version.txt` | The release's version, which the app's update check reads |
| `orbit-desktop-checksums.txt`, `.sig` | SHA-256 of every asset above, signed with the Orbit release key |

- Asset names never change, so `releases/latest/download/<asset>` always leads to the newest stable build.
- The version in `desktop/Cargo.toml` must match the tag, or the build fails.
- Without all six [Apple secrets](#set-up-apple-signing-one-time), the release ships only the Linux packages. It never carries an unsigned macOS app.
- The repository variable `ORBIT_DESKTOP_RELEASE` set to exact lowercase `false` turns the desktop jobs off for tag pushes and candidate runs (desktop assets are omitted). Unset or any other value (including `False`) leaves them on. Backfills ignore it.
- With a candidate and desktop enabled, having all six Apple secrets set causes `desktop-preflight` to fail before CLI signing and publication.

## Retry a failed publication

Fix the cause and re-run the failed job in Actions. On a fresh tag build or backfill, a `build-desktop` or `publish-desktop` failure never holds back the CLI release. On a candidate run, a `build-candidate-desktop` failure prevents `record-candidate` from producing a usable candidate (start a new candidate run instead of re-running it). On a tag push reusing a candidate, a candidate-specific `desktop-preflight` failure stops `prepare-release` and blocks CLI signing and publication until resolved.

- A retry adds only what is missing. It never replaces an attached file, and it computes the checksums from the published files.
- The manifest and its signature go up last. Once they are published, the set is final.
- If a published manifest does not match the packages, the job stops before it uploads. Fix it in a new release. A release that shipped Linux only therefore cannot gain macOS later.
- Runs for the same tag publish one after the other.

For a release that shipped with no desktop packages, see [Backfill desktop bundles](./RB-15-release.md#desktop-backfill).

## Verify a download

Take `release-signing.pub` from [`npm/release-signing.pub`](../../npm/release-signing.pub) at the release tag:

```bash
openssl dgst -sha256 -verify release-signing.pub -signature orbit-desktop-checksums.txt.sig orbit-desktop-checksums.txt
shasum -a 256 --check --ignore-missing orbit-desktop-checksums.txt
```

On macOS, `spctl --assess --type execute --verbose /Applications/Orbit.app` should report `source=Notarized Developer ID`.

<a id="set-up-apple-signing-one-time"></a>

## Set up Apple signing (one-time)

These steps are manual. Nothing in the repository creates or stores the credentials.

1. Join the Apple Developer Program. An organization needs a D-U-N-S number, and its name appears on the signature. Only the Account Holder can create the certificate.
2. Create a **Developer ID Application** certificate in Xcode (Settings → Accounts → Manage Certificates). Notarization rejects the *Apple Development* and *Apple Distribution* types.
3. Export it with its private key from Keychain Access as a `.p12` with a strong password. Copy it with `base64 -i developer-id.p12 | pbcopy`, and delete the file once the secret is saved.
4. Run `security find-identity -v -p codesigning`. It prints the identity, `Developer ID Application: <name> (<team id>)`.
5. Create an app-specific password for the Apple ID at account.apple.com. The Apple ID needs two-factor authentication.
6. Add six Actions secrets:

   | Secret | Value |
   |---|---|
   | `APPLE_CERTIFICATE` | The base64 text from step 3 |
   | `APPLE_CERTIFICATE_PASSWORD` | The password of the `.p12` |
   | `APPLE_SIGNING_IDENTITY` | The whole identity from step 4 |
   | `APPLE_ID` | The Apple ID's email address |
   | `APPLE_PASSWORD` | The app-specific password from step 5 |
   | `APPLE_TEAM_ID` | The ten characters in the parentheses |

The next release tag then builds the macOS app. Its first notarization can take hours; later ones take minutes.

The certificate is valid for five years. When you renew it, update `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` and `APPLE_SIGNING_IDENTITY`. If you revoke the app-specific password, replace `APPLE_PASSWORD`.
