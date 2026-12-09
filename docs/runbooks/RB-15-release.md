---
id: RB-15-release
type: runbook
summary: Cut and verify an Orbit release across agent plugins, Cargo, GitHub artifacts, Homebrew, npm, and the human Cursor marketplace follow-up.
tags: [operations, release, plugins, npm, signing]
paths: [".github/workflows/release.yml", "plugin/**", "npm/**", "scripts/release/release-check.sh"]
related_features: [orbit-docs-plugin]
last_validated: 2026-12-08
---

# Release Orbit

This runbook keeps the Cargo workspace version, Claude/Codex/Cursor plugin
manifests, the `@orbit-tools/cli` npm proxy, and the GitHub Release tag in
lockstep. The npm package downloads the
native binary for its own version during postinstall, so version drift either
installs the wrong release or fails the download.

See [RELEASING.md](../../RELEASING.md) for the higher-level release checklist,
branch promotion policy, and CHANGELOG process. For a hotfix, first land the fix
on `agent-main` with review and CI, then cherry-pick it onto a branch from
`origin/main` and open a PR noting any conflict resolution. Release the patch
from `main`, then back-port only release bookkeeping. The main-first exception
is limited to a red `agent-main` or a fix that cannot wait for its review;
state the reason in the hotfix PR and back-port the fix and bookkeeping. See
the [hotfix flow](../../RELEASING.md#hotfix-flow) for the full procedure.

## Account setup (one-time)

The `@orbit-tools` scope has publish-time 2FA enabled, so npm releases are
published manually from a maintainer's machine and prompt for an OTP. No
`NPM_TOKEN` secret is needed in this repository.

GitHub Releases require `ORBIT_RELEASE_SIGNING_KEY_PEM`, a PEM-encoded private
key whose public half matches
[`npm/release-signing.pub`](../../npm/release-signing.pub). The release
workflow signs `orbit-checksums.txt` as `orbit-checksums.txt.sig`;
`install.sh`, the npm postinstall, and `orbit update` authenticate
that signature before trusting release-hosted SHA-256 values. The same key
signs `orbit-desktop-checksums.txt` for the desktop app, which the app's update
check verifies before it offers an update
([desktop/README.md](../../desktop/README.md#auto-update)). The app carries its
own copy of the Rust trust set, so it is the fourth trust set in the rotation
below.

The desktop release jobs run on every release tag unless the repository
variable `ORBIT_DESKTOP_RELEASE` is `false`. The Linux bundles need no other
secret. The macOS bundle needs six Apple signing and notarization secrets.
Without all six, the release skips only macOS and warns which secrets are
missing. The account steps and the secret list are in
[desktop/README.md](../../desktop/README.md#one-time-setup).

All four shipped release-signing trust sets contain only `orbit-release-key-3`,
valid through `2029-12-31` and not revoked: [`install.sh`](../../install.sh),
[`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js),
[`orbit-common::security::release::TRUSTED_RELEASE_KEYS`](../../crates/orbit-common/src/security/release.rs)
(used by `orbit update` and bundled Bubblewrap verification), and the desktop
app's copy in [`desktop/src/update/trust.rs`](../../desktop/src/update/trust.rs).
[`scripts/release/check-installer-pubkey.sh`](../../scripts/release/check-installer-pubkey.sh)
fails CI when any of them disagree. No successor is pre-staged. Ship successor
trust in all four surfaces before signing releases with that key.

Key IDs are generation labels, not dates. During verification the installers
try each known public key, then reject a matching key when its `not_after`
date has passed or its `revoked_at` field is set. The shell and npm installers
validate every record's non-empty `not_after` and `revoked_at` as exactly
`YYYY-MM-DD` before accepting any signature. A malformed date aborts installation;
an empty date remains optional.

> **Operator custody requirement.** Keep the successor private key in custody
> independent from the primary. Storing both private halves together defeats
> the overlap window's protection.

## Steps to cut a release

Before step 1, decide the version. Run
`scripts/release/release-breaking-changes.py --range v<prev>..HEAD` (RELEASING.md
[step 1](../../RELEASING.md#1-survey-commits-since-the-last-tag)). It reports
**minor** when a landed task carries the `breaking-change` tag or the detector
finds a breaking signal (schema or layout version bump, removed CLI command,
flag or possible value, non-additive MCP schema change, new field on a
persisted `deny_unknown_fields` type, new deprecated config key, removed
seeded asset). Otherwise it reports **patch**. It also drafts the Breaking
Changes bullets from each task's `Breaking:` note. The human confirms the
candidates and the bump in
[step 3](../../RELEASING.md#3-confirm-breaking-changes-with-the-human). Use the
script's version unless the human overrides it, and tag any confirmed
*detected, untagged* task `breaking-change`.

The MCP check includes closing an existing object's `additionalProperties`,
including when the old schema omitted that keyword. Removing a branch's
`type` inside `oneOf` is also a breaking signal: widening a branch can make
an input match two alternatives, so the schema rejects it. Reopening a root
object, removing a root type constraint, and inserting a provably disjoint
`oneOf` alternative remain additive. Offline CLI fixtures in
`scripts/release/test-release-breaking-changes.py` check these classifications.

1. **Bump Cargo, npm, and MCP Registry metadata together.**

   - Update `[workspace.package].version` in
     [`Cargo.toml`](../../Cargo.toml).
   - Update `.version` in
     [`npm/package.json`](../../npm/package.json). The npm postinstall in
     [`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js)
     derives the GitHub binary tag from this version.
   - Update the top-level `.version` and `.packages[0].version` in
     [`server.json`](../../server.json). The registry metadata must reference
     the npm package version that contains its matching `mcpName` ownership
     marker; published npm versions are immutable.
   - Update `.version` in `plugin/.claude-plugin/plugin.json`,
     `plugin/.codex-plugin/plugin.json`, and `plugin/plugin.json`.
   - Pin MCP launch args in `plugin/mcp.json`, `plugin/.mcp.json`, and
     `plugin/.codex-plugin/plugin.json` to
     `npx -y @orbit-tools/cli@<version> mcp serve`. Do not use `@latest`.
   - Run `cargo update --workspace` to refresh `Cargo.lock` without
     third-party dependency drift.
   - Update `[package].version` in
     [`desktop/Cargo.toml`](../../desktop/Cargo.toml) and run
     `cargo update --workspace --manifest-path desktop/Cargo.toml`. The
     desktop build fails when this version doesn't match the tag.

   For a major version bump, first follow
   [RELEASING.md's CHANGELOG archiving policy](../../RELEASING.md#changelog-archiving).

2. **Sync and verify plugin assets.** `crates/orbit-core/assets/skills/orbit/`
   is canonical. Run `scripts/plugins/sync-plugin-skills.sh` to refresh the committed
   package mirror. CI runs it with `--check` and rejects drift.

3. **Run the install smokes.** `scripts/plugins/smoke-plugin-install.sh` installs the
   repository plugin into scratch Claude Code and Codex config roots and checks
   their MCP and skill assets; it also builds an invalid candidate and requires
   both plugin validators to refuse it. Cursor has no supported headless plugin runner,
   so its leg creates the documented local symlink and validates the Agent
   Plugins 1.0 root manifests. npm download/signature coverage stays solely in
   `scripts/release/smoke-npm-install.sh`.

4. **Run `make release-check`.** Before the new npm package and GitHub Release
   exist, this normally reports only local-to-remote drift against the previous
   version. Any Cargo, `npm/package.json`, or `server.json` mismatch is a local
   error and must be fixed before tagging.

5. **Keep the npm smoke current.** If this release changes any non-interactive
   command driven by
   [`scripts/release/smoke-npm-install.sh`](../../scripts/release/smoke-npm-install.sh)
   (`orbit init`, `workspace init`, or `mcp serve`), land the script
   update on the same commit as the tag.

   Before publishing, run `scripts/release/smoke-npm-install.sh --local-package-check`
   to pack and inspect the local npm payload without lifecycle scripts, then
   `scripts/release/smoke-npm-install.sh --local-binary-check target/debug/orbit`
   against `make build`'s candidate. The functional smoke uses fake source
   credentials and isolated host/workspace roots to check credential rejection,
   explicit `ORBIT_ROOT` MCP discovery and fail-closed agent authority. These
   modes do not fetch the unpublished version or prove its install/signature
   chain; the default smoke still provides that proof after npm publication.

6. **Land the release preparation on `agent-main` through a pull request.**
   Keep the Cargo, npm, and `server.json` version bumps, lockfile refresh, and
   any smoke update together. Four required PR checks gate that merge:
   `Check / Clippy / Test`, `Test shard 1/3`, `Test shard 2/3`, and
   `Test shard 3/3`. The `agent-main` ruleset requires all four before merge
   and blocks merge commits, so squash or rebase the PR once they pass. Step 7
   tags the commit that lands.

7. **Tag the release commit on `agent-main`.** A squash or rebase merge writes a
   new commit, so the PR head and your local `HEAD` are not the release. Read
   the landed commit from GitHub
   (`gh pr view <PR> --json mergeCommit --jq .mergeCommit.oid`), put it in
   `release`, and tag that SHA explicitly. The block stops before tagging or
   pushing unless the fetched `origin/agent-main` contains it.

   ```bash
   git fetch origin &&
   release=<merged-commit-sha> &&
   git merge-base --is-ancestor "$release" origin/agent-main &&
   git tag -a vX.Y.Z -m "orbit vX.Y.Z" "$release" &&
   git push origin vX.Y.Z
   ```

   A failed `is-ancestor` means the SHA is not on `agent-main`, usually the PR
   head instead of the landed commit. Fix `release`; a pushed wrong tag starts
   the release workflow and needs a new patch release.

   The metadata step accepts only `vMAJOR.MINOR.PATCH`, optionally followed
   by a prerelease suffix such as `-rc.1`; it rejects other tags before
   writing release outputs. A prerelease tag creates a GitHub Release marked
   as a prerelease and skips the Homebrew tap update; stable tags update the
   tap. Homebrew formula inputs pass through environment
   variables and are validated before becoming Ruby literals. The tap checkout
   disables credential persistence, and only the push command receives the
   token's authorization header. `make ci-fast` checks this job for expressions
   inside shell scripts and runs offline release-workflow regression fixtures.

8. **Watch [`.github/workflows/release.yml`](../../.github/workflows/release.yml).**
   Its jobs:

   - build four platform CLI tarballs;
   - generate and sign the combined checksum manifest, then create the GitHub
     Release;
   - build the static bundled Bubblewrap that the release publishes for Linux
     hosts whose own `bwrap` is missing or lacks `--bind-fd` (see
     [linux-sandbox.md](RB-11-linux-sandbox.md));
   - update the Homebrew tap;
   - smoke the tagged shell installer and search help on macOS and Ubuntu;
   - smoke the bundled-Bubblewrap fallback on Ubuntu 22.04;
   - unless `ORBIT_DESKTOP_RELEASE` is `false`, build the Linux `.deb` and
     `.AppImage` for x86_64 and arm64 and, when all six Apple secrets are
     present, the signed and notarized universal macOS `.dmg`, then attach
     exactly the bundles built with `orbit-desktop-version.txt` and their
     signed `orbit-desktop-checksums.txt`. `desktop-preflight` decides which
     legs run. A missing secret skips only macOS, with a warning naming it.
     A failed Linux leg holds back the desktop assets until it's fixed and
     re-run. These jobs run beside the CLI release and never block it.

   Review the result of every job. These jobs run after the tag exists, so they
   are not PR checks and cannot gate the release preparation PR; the four
   required checks in step 6 are the merge gates on `agent-main`. No sweep is
   guaranteed to queue a failed job: `qa-sweep` validates recent changes by
   hand, not CI results, and the `ci-failure-sweep` routine that files GitHub
   Actions failures is seeded disabled and applies its own current-failure
   rules. For each failed job, verify that an open repair task covers it, or
   file one. The desktop jobs never block the CLI release, so a desktop failure
   does not hold steps 9 and 10 or the promotion. Promotion waits for the
   applicable CLI checks: every bullet except the desktop one. On a prerelease
   tag the Homebrew tap update is skipped by design, since `bump-homebrew-tap`
   runs only when `prerelease` is `false`; that skipped result is expected, not
   a failure.

9. **Publish npm manually** from the merged commit:

   ```bash
   cd npm
   npm publish --access public
   # Enter the OTP from your authenticator when prompted.
   ```

   Publish once the GitHub Release exists: the `publish-release` job of step 8
   creates it, and the tap and installer smokes do not have to finish first.
   Manual publication cannot use GitHub OIDC provenance. Keep the interval
   between the GitHub Release and npm publish short; plugin MCP configs pin
   `@orbit-tools/cli@<version>`, so a marketplace or plugin install before npm
   publish cannot fetch that exact package.

10. **Verify after npm publish.**

   ```bash
   make release-check
   ./scripts/release/smoke-npm-install.sh
   ```

   Re-run
   [`.github/workflows/smoke-npm-install.yml`](../../.github/workflows/smoke-npm-install.yml)
   with the release tag in its `tag` input. The tag-triggered run often starts
   before npm publish and is expected to fail its version assertion; the
   post-publish versioned run must be green.

   For a normal release, once this versioned run is green and the applicable
   step 8 CLI checks are green too, follow
   [RELEASING.md §10b](../../RELEASING.md#10b-promote-to-main) to open a
   promotion PR for the tagged release commit (not the moving `agent-main`
   tip) into `main`, and
   [§10c](../../RELEASING.md#10c-confirm-main-and-agent-main-agree) to confirm
   `main` holds that commit, in the same session. Hotfix releases are already
   on `main`; follow the hotfix flow and complete its back-port instead.

11. **Submit the Cursor marketplace listing manually.** See
    [Cursor marketplace listing](#cursor-marketplace-listing).

## Desktop backfill

A release whose desktop jobs were skipped or never ran (v0.29.0 shipped
without desktop bundles) can get them later without a new tag. In Actions,
open the `release` workflow and choose **Run workflow** on a branch that
carries the current workflow, with `tag` set to the existing release tag. The
manual run:

- runs only `desktop-preflight`, `build-desktop` and `publish-desktop`, never
  a CLI build, the Homebrew tap or the installer smokes;
- refuses a tag that isn't `vMAJOR.MINOR.PATCH` or has no GitHub Release;
- checks out the tag's source and builds it with the current workflow, so the
  tag's `desktop/Cargo.toml` version must still match the tag;
- ignores `ORBIT_DESKTOP_RELEASE`, since the run is itself the request;
- adds macOS only when all six Apple secrets are present, as a tag push does;
- attaches missing assets under the same rules as a release: published bytes
  are never replaced, and a published manifest that doesn't match the
  available bundles stops it before any upload.

A release that already carries a Linux-only manifest can't gain a macOS bundle
this way. That is a manifest conflict by design: fix forward, and macOS ships
in the next release.

A backfill, a tag-push publish, and a rerun for the same tag attach assets one
at a time. The publisher already uploading finishes, and the others wait. The
waiting run then sees the finished manifest, so a full plan that follows a
Linux-only publish stops before uploading the macOS disk image. A different
tag publishes on its own. Each waiting attempt stays queued until the active
publisher finishes.

Running a backfill against a real release is an operator decision. Check the
release's assets afterwards with the verification commands in
[desktop/README.md](../../desktop/README.md#releases).

## Cursor marketplace listing

Cursor's curated catalog is human-reviewed. The tag workflow, GitHub Release,
Homebrew tap, and npm publish do not submit or update the listing.

Required procedure after the git tag and matching `@orbit-tools/cli`
version exist:

1. Submit or update [https://cursor.com/marketplace/publish](https://cursor.com/marketplace/publish)
   using [https://github.com/constellation-works/orbit](https://github.com/constellation-works/orbit)
   and the `plugin/` subdirectory (Agent Plugins 1.0 `plugin.json` and
   `mcp.json` at the plugin root). Do not add `plugin/.cursor-plugin`.
2. Identify stale listing **2280865**, which still installs/describes
   `danieljhkim/orbit` at **0.5.1**. Leave that historical provenance in place;
   active distribution ownership is `constellation-works`.
3. Install through Cursor plugin search (not only a local
   `~/.cursor/plugins/local/orbit` symlink) and verify the listed version plus
   MCP surface match this release:
   `npx -y @orbit-tools/cli@<version> mcp serve`.
4. If review stalls, escalate to `marketplace-publishing@cursor.com`. Do not
   send that mail from CI or assume a public catalog push API exists.

## Publish the Official MCP Registry record

After the GitHub Release and its matching `@orbit-tools/cli` version are
public, a repository maintainer may manually dispatch the
`publish-mcp-registry` workflow. It never runs from a push or tag event.

1. Confirm the release tag is published and non-draft, and that its
   `server.json`, `npm/package.json`, and public npm metadata all identify
   `io.github.constellation-works/orbit`, `@orbit-tools/cli`, and the tag
   version. The registry command remains exactly `mcp serve`; it must not
   include `--operator`.
2. In GitHub Actions, select **publish-mcp-registry**, choose a trusted
   repository ref containing the workflow, and supply the explicit release tag
   (for example, `v0.19.0`). The workflow resolves that tag to a commit after
   checking its published, non-draft GitHub Release, then checks out that
   commit. It does not check out or publish an arbitrary input ref.
3. Review the public readback step. It verifies the registry name, version,
   npm package, and fixed `mcp serve` package arguments after publishing.

The workflow uses four credential instances across three kinds:

- `MCP_REGISTRY_PAT_TOKEN` is the manually provisioned repository Actions
  secret. Keep it dedicated to this purpose: it is used only for the GitHub
  membership preflight and the Registry GitHub token exchange. Do not
  substitute a personal `gh` credential or the Homebrew TAP token, and never
  paste the PAT into workflow inputs or logs.
- `GITHUB_TOKEN` is the read-only token GitHub Actions issues separately to
  each job. The `verify-release` job uses its token for the GitHub Release and
  tag lookups. The `publish` job uses its own token when the pinned
  `actions/checkout` action checks out the verified commit; its `token` input
  defaults to `github.token`.
- The short-lived Registry token, issued by the exchange, is the publish
  credential. The publish step uses it and nothing else.

Only those two steps receive the PAT, as a step environment variable. Each
script unexports it so no child inherits it. Curl reads the membership
Authorization header and the Registry exchange JSON body from stdin; the PAT
never appears in a child environment or process argument. The exchange returns
a short-lived Registry token, which the workflow saves in the pinned
publisher's private token-file format. The publish step runs with no PAT in its
environment, uses that token, and deletes the file afterwards.
`scripts/release/test-mcp-registry-publish-workflow.sh` checks this handoff offline with
synthetic credentials; run it after any edit to the workflow.

The preflight calls GitHub's active organization-memberships endpoint and
requires the selected `constellation-works` membership to be `active` with
role `admin` (GitHub's API value for an organization administrator). Configure
the PAT with read-only GitHub access sufficient to
read that organization membership: for a fine-grained PAT, select the
`constellation-works` organization and grant **Organization permissions →
Members: Read-only**. It needs no write, repository-content, or TAP access;
the workflow uses its read-only `GITHUB_TOKEN` to inspect the public release.
Do not broaden the PAT automatically if the preflight fails. A `missing` or
non-admin result means an organization administrator must correct the dedicated
token's grant before another manual dispatch. The workflow prints only the
selected membership state and role, never tokens, authorization headers, raw
JWTs, or raw authentication responses.

The workflow downloads `mcp-publisher` v1.8.1 for Linux amd64 and verifies its
SHA-256 before validating metadata, authenticating, and publishing. An HTTP
lookup failure, invalid membership JSON, or selected membership missing its
state or role prints the fixed `GitHub membership lookup failed` diagnostic;
parser output and the response body are not logged. Login and publish failures
also print fixed messages instead of the tool's output. It is safe to rerun only
after resolving a failed preflight or public-readback error; npm versions and
release tags are immutable.

## Continuous npm-install verification

The `smoke-npm-install.yml` workflow runs on macOS and Ubuntu weekly, on every
`v*` tag, and by manual dispatch. It resolves the package and exact version from
the checked-out `server.json`, then executes that version through `npx`, thereby
exercising the npm postinstall binary download and checksum/signature
verification. It then initializes an isolated Orbit home and workspace and
drives the metadata-declared `mcp serve` command through JSON-RPC `initialize`
and `tools/list`.

The smoke runs against published artifacts, not the local package. Its pass
criterion is that the installed version matches the requested tag when one is
present and that the MCP response advertises Orbit tools. Windows is not
covered; the npm proxy publishes only macOS and Linux packages.

The tag assertion can be tested without network access:

```bash
./scripts/release/smoke-npm-install.sh --dry-run-version-assertion
```

## Npm-install smoke: two artifacts

The workflow has two refs, and they can differ:

- **Workflow definition**: the ref that runs `smoke-npm-install.yml`. For a tag push it is
  the tag, for the weekly cron the default branch, and for a manual dispatch the `--ref`
  (`gh workflow run --ref` names the branch or tag that holds the workflow file).
- **Checkout**: `inputs.tag` when set, otherwise `github.ref`. The workflow checks out that
  ref, and the smoke script, `server.json` and `npm/package.json` all come from that tree.
  The checkout also decides the layout: `scripts/release/smoke-npm-install.sh`, or, on a
  checkout that predates the `scripts/` subject folders, the flat copy directly under
  `scripts/`. So a `tag` run of an older release uses that release's own script.

The npm version installed is `packages[0].version` in the checkout's `server.json`; the
smoke also requires that file's top-level `version` and `npm/package.json` to agree with
it. The workflow ref does not choose the version. When a tag is supplied, the smoke also asserts that the installed CLI
matches it.

| Trigger | Workflow definition from | Checkout (script, `server.json`) from | npm version comes from |
|---|---|---|---|
| push of tag `vX.Y.Z` | that tag | that tag | that tag's `server.json` |
| `workflow_dispatch`, no `tag` | the `--ref` | the `--ref` | that ref's `server.json` |
| `workflow_dispatch`, `tag=vX.Y.Z` | the `--ref` | `vX.Y.Z` | `vX.Y.Z`'s `server.json` |
| weekly cron | the default branch | the default branch | that branch's `server.json` |

A green versioned smoke needs the metadata-declared npm version to be published and a
checkout whose script speaks the CLI's current non-interactive contract.

If the post-publish smoke is red:

1. Confirm `npm view @orbit-tools/cli version` equals the tag without `v`.
2. Read the failing step and the captured stdout/stderr.
3. Classify the failure:
   - A script-only contract issue is fixed on `agent-main`. Check the fix with the
     branch-side run in step 4, which needs the branch's `server.json` to name a published
     version. Do not retag or publish a second npm version.
   - A bad published binary, package, or release asset requires the next patch
     release. Tags and npm versions are immutable.
4. A maintainer with Actions write permission picks the form by what the run must prove:

   - **Branch-side script check** (a script fix on `agent-main`, no tag):

     ```bash
     gh workflow run smoke-npm-install.yml --ref agent-main
     ```

     The definition, checkout, script and `server.json` all come from `agent-main`, so the
     run tests the branch's script against the npm version that branch declares. It can go
     green only when that version is already published. If `agent-main` names a version that
     is not yet published (for example, an integration tip whose `server.json` names 0.60.0
     before that release), the run fails at install, before the MCP checks, so it does not
     test the script's contract; use another form.

   - **Current workflow against a published tag** (the post-publish run, or a fix to
     `smoke-npm-install.yml` such as its checkout or layout steps):

     ```bash
     gh workflow run smoke-npm-install.yml --ref agent-main -f tag=vX.Y.Z
     ```

     The definition comes from `agent-main`, where workflow changes land first; the
     checkout, script, `server.json` and npm version come from `vX.Y.Z`. The tag's own
     script runs, so a script fix on `agent-main` is not exercised by this form.

   - **Rerun a tag's original run** (reproduce it as released):

     ```bash
     gh workflow run smoke-npm-install.yml --ref vX.Y.Z -f tag=vX.Y.Z
     ```

     The definition and checkout both come from the tag, so this loads that tag's historical
     workflow file and never receives a workflow fix.

Every `tag=` dispatch checks out that tag's script, so none of them runs a script fix made
on `agent-main`. Do not use one after a script-only fix.

## Release signing key rotation and revocation

Normal rotation uses an overlap window:

1. Generate the successor keypair offline, with independent private-key
   custody. Add the public half to **every** trust set in `install.sh`,
   [`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js),
   [`orbit-common::security::release::TRUSTED_RELEASE_KEYS`](../../crates/orbit-common/src/security/release.rs)
   and [`desktop/src/update/trust.rs`](../../desktop/src/update/trust.rs)
   with the same new key ID and expiry (`not_after` / npm `notAfter`).
2. Publish a release and npm package still signed by the old key that ship
   both old and successor trust in the shell installer, npm installer,
   native binary and desktop app, with the desktop jobs on (and the Apple
   secrets present, for macOS) so the desktop app updates to the new trust. Verify all four trust sets before
   switching the signer. A desktop app older than this release reports the
   first successor-signed update as rejected, and must be updated by hand.
3. Update `ORBIT_RELEASE_SIGNING_KEY_PEM` and
   [`npm/release-signing.pub`](../../npm/release-signing.pub), then cut the
   first release signed by the successor.
4. After the overlap window, remove the old key or mark its revocation date
   (`revoked_at` / npm `revokedAt`) in all four trust sets.

Emergency revocation only protects users who upgrade: already-published npm
packages retain their embedded trust sets. Publish a patch signed by a
non-revoked key, deprecate affected npm versions, and announce the required
upgrade.

Installer trust overrides are explicit trust-boundary changes.
`ORBIT_RELEASE_TRUSTED_KEYS_FILE` replaces the full key set and requires
`ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1`.
`ORBIT_RELEASE_PUBLIC_KEY_FILE` is a deprecated single-key override and
requires its matching acknowledgement variable. The two overrides cannot be
used together. `orbit update` honors `ORBIT_RELEASE_TRUSTED_KEYS_FILE` with the
same acknowledgement and record format, and does not honor
`ORBIT_RELEASE_PUBLIC_KEY_FILE` on its own. Setting both is an error there too.

## What `make release-check` enforces

[`scripts/release/release-check.sh`](../../scripts/release/release-check.sh) compares:

- `[workspace.package].version` in `Cargo.toml`;
- `[package].version` in `desktop/Cargo.toml`;
- `.version` in `npm/package.json`;
- `.version` in the Claude, Codex, and Agent Plugins 1.0 manifests;
- the server name, package identity, launch arguments, and both version fields
  in `server.json`;
- Cursor/Claude/Codex MCP launch pins
  (`npx -y @orbit-tools/cli@<version> mcp serve`, never `@latest`);
- active distribution ownership (`constellation-works` /
  `https://github.com/constellation-works`) on plugin authors, Codex
  `developerName`, and `.claude-plugin/marketplace.json`;
- `npm view @orbit-tools/cli version`, when npm is available;
- the latest `gh release list -L 1` tag, when GitHub CLI access is available.

It also runs both plugin validators and the canonical-skill mirror drift check.
Missing `npm` or `gh` skips that remote source with a stderr note. Local
Cargo/npm/plugin/registry-metadata drift always fails. Cursor marketplace
submission remains a manual post-publish step.

Claude Code installs through `/plugin marketplace add constellation-works/orbit` and
`/plugin install orbit`; Codex installs through its Git marketplace commands.
Cursor uses `~/.cursor/plugins/local/orbit` pointing at `plugin/`, whose root
`plugin.json` and `mcp.json` are the Agent Plugins 1.0 contract. Public Cursor
Marketplace publication remains a human follow-up as documented above.

<!-- ORB-10995 -->
