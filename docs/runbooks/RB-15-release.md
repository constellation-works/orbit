---
id: RB-15-release
type: runbook
summary: Cut and verify an Orbit release across agent plugins, Cargo, GitHub artifacts, Homebrew, npm, and the human Cursor marketplace follow-up.
reader: "a maintainer cutting, verifying, backfilling or rotating keys for an Orbit release"
question: "how do I cut and verify an Orbit release across plugins, npm, GitHub, Homebrew and desktop?"
tags: [operations, release, plugins, npm, signing]
paths: [".github/workflows/release.yml", "plugin/**", "npm/**", "scripts/release/release-check.sh"]
related_features: [orbit-docs-plugin]
last_validated: 2026-12-13
created_date: 2026-05-12
---

# Release Orbit

Check breaking changes before cutting and verifying an Orbit release across Cargo, agent plugins, npm, GitHub, Homebrew and desktop. This runbook covers the exact plugin, npm, signing-key, backfill and MCP Registry procedures; use [RELEASING.md](../../RELEASING.md) for the high-level checklist, branch policy and changelog rules.

```bash
scripts/release/release-breaking-changes.py --range v<prev>..HEAD
```

**On this page**

- [Cut a release](#cut-a-release)
- [Backfill desktop bundles for an existing release](#backfill-desktop-bundles-for-an-existing-release)
- [Submit the Cursor marketplace listing](#submit-the-cursor-marketplace-listing)
- [Publish the Official MCP Registry record](#publish-the-official-mcp-registry-record)
- [Verify npm installs continuously](#verify-npm-installs-continuously)
- [Triage a red npm-install smoke](#triage-a-red-npm-install-smoke)
- [Set up release accounts and signing keys (one-time)](#set-up-release-accounts-and-signing-keys-one-time)
- [Rotate or revoke the release signing key](#rotate-or-revoke-the-release-signing-key)
- [Check what `make release-check` enforces](#check-what-make-release-check-enforces)
- [Related references](#related-references)

<a id="steps-to-cut-a-release"></a>

## Cut a release

Keep the Cargo workspace version, Claude/Codex/Cursor plugin manifests, `@orbit-tools/cli` npm proxy and GitHub Release tag in lockstep. During postinstall, the npm package downloads the native binary matching its own version. Version drift installs the wrong release or fails the download.

### Decide the version

Run `scripts/release/release-breaking-changes.py --range v<prev>..HEAD` first, replacing `<prev>` with the last release version ([RELEASING.md step 1](../../RELEASING.md#1-survey-commits-since-the-last-tag)).

The script reports **minor** when a landed task carries the `breaking-change` tag or the detector finds a breaking signal. Otherwise it reports **patch**. It also drafts the `### Breaking` section with one line per change in the form `X -> do Y`, from each task's `Breaking:` execution-summary note ([RELEASING.md breaking records](../../RELEASING.md#the-breaking-change-tag-and-breaking-notes)).

The detector flags these mechanical signals:

- a schema or layout version bump;
- a removed CLI command, flag or possible value;
- a non-additive MCP (Model Context Protocol) schema change;
- a new field on a persisted `deny_unknown_fields` type;
- a new deprecated config key; or
- a removed seeded asset.

The human confirms the candidates and bump in [RELEASING.md step 3](../../RELEASING.md#3-confirm-breaking-changes-with-the-human). Use the script's version unless the human overrides it. Tag any confirmed *detected, untagged* task `breaking-change`.

For MCP schemas, two subtle edits count as breaking: closing an existing object's `additionalProperties` (even when previously omitted), and removing a branch's `type` inside `oneOf`. Widening a `oneOf` branch can make an input match two alternatives, so the schema rejects it.

Reopening a root object, removing a root type constraint and inserting a provably disjoint `oneOf` alternative stay additive. Offline CLI fixtures in `scripts/release/test-release-breaking-changes.py` check these classifications.

### Follow the release steps

For a major version bump, first follow [RELEASING.md's CHANGELOG archiving policy](../../RELEASING.md#changelog-archiving).

1. **Bump Cargo, desktop, npm, MCP Registry and plugin metadata together.** Update every file in [Files to bump together](#files-to-bump-together) and refresh both lockfiles without third-party drift.

2. **Sync and verify plugin assets.** `crates/orbit-core/assets/skills/orbit/` is canonical. Run `scripts/plugins/sync-plugin-skills.sh` to refresh the committed package mirror. CI runs it with `--check` and rejects drift.

3. **Run the plugin install smokes.** Run `scripts/plugins/smoke-plugin-install.sh`. It installs the repository plugin into scratch Claude Code and Codex config roots, checks their MCP and skill assets, and requires both plugin validators to refuse an invalid candidate. See [Pre-publish smoke details](#pre-publish-smoke-details) for Cursor and npm coverage.

4. **Run `make release-check`.** Before the new npm package and GitHub Release exist, this normally reports only local-to-remote drift against the previous version. Any Cargo, `npm/package.json` or `server.json` mismatch is a local error; fix it before tagging.

5. **Keep the npm smoke current and run local checks.** If this release changes `orbit init`, `workspace init` or `mcp serve`, land the [`scripts/release/smoke-npm-install.sh`](../../scripts/release/smoke-npm-install.sh) update on the same commit as the tag. Run `--local-package-check` and `--local-binary-check target/debug/orbit` ([Pre-publish smoke details](#pre-publish-smoke-details)).

6. **Land the release preparation PR on `agent-main` (the integration branch).** Keep version bumps, lockfile refreshes and any smoke update together. Open it with the label `mac-ci`, or push once after adding it, so the Mac checks run on it. Wait for all four required PR checks (`Check / Clippy / Test`, `Test shard 1/3`, `Test shard 2/3`, `Test shard 3/3`). The ruleset blocks merge commits, so squash or rebase merge.

7. **Tag the release commit on `agent-main`.** Squash or rebase writes a new commit, not the PR head or local `HEAD`. Read it with `gh pr view <PR> --json mergeCommit --jq .mergeCommit.oid` and set `release`. Before tagging, follow [RELEASING.md §9b](../../RELEASING.md#9b-confirm-the-test-jobs-ran-on-the-release-commit) and require explicit evidence that every job whose name starts with `Test` concluded `success` on that exact merged `release` SHA **and** that `Check / Clippy / Test` concluded `success` on that exact merged `release` SHA **and** that the overall CI workflow run's `conclusion` is `success` on that same SHA. `Check / Clippy / Test` runs formatting, production Clippy, documentation and the supply-chain gate and awaits `CI guardrails`, `CI QA guardrails` and `Apple target check`, so a `Test`-only check does not cover that gate.

   A green push run or required-check summary alone is insufficient: `skip` scope can skip the Test jobs (and `Check / Clippy / Test`) while GitHub reports those required checks as passing and the workflow run as `success`. If the push run is missing, or any Test job does not conclude `success`, or `Check / Clippy / Test` does not conclude `success`, or the overall CI run's `conclusion` is not `success`, follow the [full CI dispatch and verification procedure](../development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha) for that exact SHA — the manual `workflow_dispatch` fallback — and wait for the full CI run to conclude `success`, including `Check / Clippy / Test` concluding `success` and every Test job concluding `success`, before tagging.

   Start `ci-macos.yml` and `desktop-macos.yml` by hand on that exact SHA too, and wait for `success`. No push starts them, and skipped is not green.

   Run the full local Rust CodeQL suite once on that same release SHA, on Linux, and inspect its `results.sarif` before tagging. Record the CodeQL commit, bundle version and result with the step 9a evidence. A failed, incomplete or finding-bearing run holds the release; follow [RELEASING.md §9b](../../RELEASING.md#9b-confirm-the-test-jobs-ran-on-the-release-commit).

   Before creating the tag, make sure `CHANGELOG.md` has a non-empty section whose heading uses the full tag version without its leading `v`, including any prerelease suffix. For example, `v1.2.3-rc.1` requires `## 1.2.3-rc.1 - <YYYY-MM-DD>`; a stable `## 1.2.3 - ...` heading does not satisfy it. See [the exact CHANGELOG heading requirements](../../RELEASING.md#2-draft-the-changelog-entry). The shared preflight reads the selected commit rather than the worktree and rejects missing or blank notes and sections of 125,000 characters or more; release preparation PR checks validate candidate notes too. Never push a wrong tag: it starts the release workflow and needs a patch release.

   ```bash
   git fetch origin &&
   release=<merged-commit-sha> &&
   version=X.Y.Z &&
   git merge-base --is-ancestor "$release" origin/agent-main &&
   ./scripts/release/changelog-release-notes.sh "$version" --commit "$release" >/dev/null &&
   git tag -a "v$version" -m "orbit v$version" "$release" &&
   git push origin "v$version"
   ```

   To have the long build done before the tag, first start a release candidate for `release` ([RELEASING.md §9c](../../RELEASING.md#9c-build-the-release-candidate)) and wait for it to succeed. Never re-run a candidate run or its failed jobs; start a new one. A candidate builds only the commit it is started on, so if `agent-main` has moved past `release`, skip dispatch: a tag with no candidate builds normally. If you already started a candidate and it failed this check, follow [§10](../../RELEASING.md#10-tag-and-publish) for a failed candidate before tagging. If the tag run then stops at the candidate, follow [§10](../../RELEASING.md#10-tag-and-publish).

8. **Watch [`.github/workflows/release.yml`](../../.github/workflows/release.yml).** Review every job in [Release workflow jobs](#release-workflow-jobs). Verify an open repair task covers any failed job, or file one. Fresh-build and backfill desktop build/publish failures (`build-desktop`, `publish-desktop`) never block steps 9, 10 or promotion. On a tag push reusing a candidate, however, a candidate-specific `desktop-preflight` failure (for example, desktop enabled with all six Apple secrets set) stops `prepare-release` and blocks CLI signing and publication until resolved. Promotion waits for all applicable CLI checks; prereleases skip `bump-homebrew-tap` by design.

9. **Publish npm manually** from the merged commit, once step 8's `publish-release` job creates the GitHub Release. The signed candidate must already have passed all four native installer checks. The tap update and public download checks can finish later. Keep the gap short: plugin MCP configs pin `@orbit-tools/cli@<version>` and fail before npm publish. Manual publication cannot use GitHub OIDC provenance.

   ```bash
   cd npm
   npm publish --access public
   # Enter the OTP from your authenticator when prompted.
   ```

10. **Verify after npm publish.** Run both commands below, then re-run [`.github/workflows/smoke-npm-install.yml`](../../.github/workflows/smoke-npm-install.yml) with the tag in `tag`. The tag-triggered run often starts before npm publish and fails its version assertion; the post-publish run must be green. Then promote to `main` ([Promote or finish a hotfix](#promote-or-finish-a-hotfix)).

    ```bash
    make release-check
    ./scripts/release/smoke-npm-install.sh
    ```

11. **Submit the Cursor marketplace listing manually.** See [Submit the Cursor marketplace listing](#submit-the-cursor-marketplace-listing).

### Files to bump together

| File | Field or action | Rule |
|---|---|---|
| [`Cargo.toml`](../../Cargo.toml) | `[workspace.package].version` | Run `cargo update --workspace` to refresh `Cargo.lock` without third-party dependency drift. |
| [`desktop/Cargo.toml`](../../desktop/Cargo.toml) | `[package].version` | Run `cargo update --workspace --manifest-path desktop/Cargo.toml`. Desktop builds fail on tag mismatch. |
| [`npm/package.json`](../../npm/package.json) | `.version` | Postinstall in [`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js) derives the GitHub binary tag from this version. |
| [`server.json`](../../server.json) | `.version` and `.packages[0].version` | Must match the npm package carrying its `mcpName` ownership marker. Published npm versions are immutable. |
| `plugin/.claude-plugin/plugin.json`, `plugin/.codex-plugin/plugin.json`, `plugin/plugin.json` | `.version` | Keep all three plugin manifests in lockstep. |
| `plugin/mcp.json`, `plugin/.mcp.json`, `plugin/.codex-plugin/plugin.json` | MCP launch args | Pin `npx -y @orbit-tools/cli@<version> mcp serve`. Do not use `@latest`. |

### Pre-publish smoke details

Cursor has no supported headless plugin runner. Its leg in `scripts/plugins/smoke-plugin-install.sh` creates the documented local symlink and validates the Agent Plugins 1.0 root manifests (`plugin.json` and `mcp.json`). npm download and signature coverage stays solely in `scripts/release/smoke-npm-install.sh`.

Before publishing npm, run two local modes against `make build`'s candidate:

- `scripts/release/smoke-npm-install.sh --local-package-check` packs and inspects the local npm payload without lifecycle scripts.
- `scripts/release/smoke-npm-install.sh --local-binary-check target/debug/orbit` uses fake source credentials and isolated host/workspace roots to check credential rejection, explicit `ORBIT_ROOT` MCP discovery and fail-closed agent authority.

Neither local mode fetches the unpublished version or proves its install and signature chain. The default post-publish smoke still provides that proof.

### Tag rules and failure checks

Step 7's command block stops before tagging or pushing unless fetched `origin/agent-main` contains `release`. A failed `is-ancestor` means the SHA is not on `agent-main`, usually the PR head instead of the landed commit. Fix `release` before retrying.

The workflow's metadata step accepts only `vMAJOR.MINOR.PATCH`, optionally followed by a prerelease suffix such as `-rc.1`. It rejects other tags before writing release outputs. A prerelease tag creates a prerelease GitHub Release and skips the Homebrew tap update; stable tags update the tap.

Homebrew formula inputs pass through environment variables and are validated before becoming Ruby literals. The tap checkout disables credential persistence, and only the push command receives the token's authorization header. `make ci-fast` checks this job for expressions inside shell scripts and runs offline release-workflow regression fixtures.

### Release workflow jobs

| Job | What it does |
|---|---|
| `plan` | Decides what the run does and, for a tag push, whether a [release candidate](../../RELEASING.md#9c-build-the-release-candidate) fits. |
| `build-candidate-desktop`, `candidate-install`, `record-candidate` | Candidate runs only. They name no signing or publishing secret. `build-candidate-desktop` is skipped when `ORBIT_DESKTOP_RELEASE` is exact lowercase `false`; if it runs and fails, `record-candidate` does not run. |
| `build-release` | Builds four platform CLI tarballs. Skipped when a candidate is published. |
| `prepare-release` | Checks required assets, writes `orbit-version.txt` (the tag's version, so the signed list names its release) and signs the combined checksum manifest. |
| `verify-install` | Installs the signed candidate and matches its version and the signed `orbit-version.txt` entry to the tag on each supported CLI target. |
| `publish-release` | Rechecks the signed assets and tag commit before creating the GitHub Release. An existing release stops publication. |
| `build-bundled-bwrap` | Builds static bundled Bubblewrap for Linux hosts missing `bwrap` or `--bind-fd` ([RB-11-linux-sandbox.md](RB-11-linux-sandbox.md)). |
| `bump-homebrew-tap` | Updates the Homebrew tap on stable tags; skipped by design when `prerelease` is not `false`. |
| `smoke-install-macos` / `smoke-install-ubuntu` | Smokes the tagged shell installer and `orbit search --help` on macOS and Ubuntu. |
| `smoke-install-ubuntu-2204-bundled-bwrap` | Smokes the bundled-Bubblewrap fallback on Ubuntu 22.04. |
| `desktop-preflight`, `build-desktop`, `publish-desktop` | `desktop-preflight` plans the desktop legs (and refuses a candidate before CLI signing when desktop is enabled and all six Apple secrets are set). `build-desktop` runs only on fresh tag builds and manual backfills (Linux `.deb`/`.AppImage` and, with all six Apple secrets, signed notarized macOS `.dmg`); candidate reuse skips it and stages the candidate's prebuilt Linux bundles in `prepare-release`. `publish-desktop` runs after `publish-release` succeeds (or after `build-desktop` on a backfill), attaching the bundles, `orbit-desktop-version.txt` and separately signed `orbit-desktop-checksums.txt`. |

With a candidate, the signed part of a tag run is `prepare-release` and the four `verify-install` jobs; keep it to those short jobs. A hosted machine can still be slow to arrive: in v0.63.0 the `macos-15` check waited 28 minutes for one and then ran for under a minute.

Setting `ORBIT_DESKTOP_RELEASE` to exact lowercase `false` skips desktop jobs on tag pushes and candidate runs (omitting desktop assets); unset or any other value (including `False`) leaves them on, and backfills ignore it. A missing Apple secret skips only macOS and names it in a warning. On a fresh tag build, `build-desktop` and `publish-desktop` run beside the CLI release and never block it; a failed Linux leg holds back desktop assets until fixed and re-run. On a candidate run, a failed `build-candidate-desktop` job prevents `record-candidate` from recording a usable candidate. On a tag push reusing a candidate, a candidate-specific `desktop-preflight` failure blocks `prepare-release`, CLI signing and `publish-release`. Desktop checksums are signed separately in `publish-desktop`, after `publish-release` succeeds (or after `build-desktop` on a backfill).

These jobs run after the tag exists, so they are not PR checks and cannot gate step 6's preparation PR. Step 6's four required checks gate `agent-main`.

No sweep is guaranteed to queue a failed job. `qa-sweep` (an auto-task, or saved task template) validates recent changes by hand, not CI results. The `ci-failure-sweep` routine (a scheduled job that files GitHub Actions failures) is seeded disabled and applies its own current-failure rules.

### Promote or finish a hotfix

For a normal release, once step 10's versioned npm smoke and all applicable step 8 CLI checks are green, follow [RELEASING.md §10b](../../RELEASING.md#10b-promote-to-main). Open a promotion PR for the tagged release commit—not the moving `agent-main` tip—into `main` (the production branch).

Confirm `main` holds that commit in the same session with [RELEASING.md §10c](../../RELEASING.md#10c-confirm-main-and-agent-main-agree).

For a hotfix, first land the fix on `agent-main` with review and CI. Then cherry-pick it onto a branch from `origin/main` and open a PR noting any conflict resolution. Release the patch from `main`, then back-port only release bookkeeping. The next promotion can conflict on the version and changelog lines, because that back-port does not join the two histories. Follow [Promoting the first release after a hotfix](../../RELEASING.md#promoting-the-first-release-after-a-hotfix), then the normal promotion. Leave `agent-main` unchanged for that conflict.

The main-first exception applies only when `agent-main` is red or a fix cannot wait for its review. State the reason in the hotfix PR and back-port both the fix and bookkeeping. See the [hotfix flow](../../RELEASING.md#hotfix-flow) for the full procedure.

<a id="desktop-backfill"></a>

## Backfill desktop bundles for an existing release

A release whose desktop jobs were skipped or never ran—such as `v0.29.0`—can gain its desktop bundles later without a new tag. Running a backfill against a real release is an operator decision.

In GitHub Actions, open the `release` workflow and choose **Run workflow** on a branch carrying the current workflow. Set `tag` to the existing release tag and leave `candidate_version` and `candidate_commit` empty; those start a [release candidate](../../RELEASING.md#9c-build-the-release-candidate), and a run given both kinds of input is refused.

The manual run:

- runs only `plan`, `desktop-preflight`, `build-desktop` and `publish-desktop`, never a CLI build, the Homebrew tap or installer smokes;
- refuses a tag that is not `vMAJOR.MINOR.PATCH` (with an optional prerelease suffix) or has no GitHub Release;
- checks out the tag's source and builds it with the current workflow, so the tag's `desktop/Cargo.toml` version must still match the tag;
- ignores `ORBIT_DESKTOP_RELEASE`, because the run is itself the request;
- adds macOS only when all six Apple secrets are present, as a tag push does; and
- attaches missing assets under release rules: published bytes are never replaced, and a conflicting published manifest stops the run before any upload.

A release that already carries a Linux-only manifest cannot gain a macOS bundle this way. That manifest conflict is by design: fix forward, and ship macOS in the next release.

A backfill, a tag-push publish and a rerun for the same tag attach assets one at a time. The active publisher finishes while later attempts stay queued. A waiting run then sees the finished manifest, so a full plan after a Linux-only publish stops before uploading the macOS disk image.

A different tag publishes on its own. Check the release's assets afterwards with the [verification commands](./RB-52-desktop-release.md#verify-a-download).

<a id="cursor-marketplace-listing"></a>

## Submit the Cursor marketplace listing

Cursor's curated catalog is human-reviewed. The tag workflow, GitHub Release, Homebrew tap and npm publish do not submit or update the listing. Run this after the git tag and matching `@orbit-tools/cli` version exist.

1. Submit or update [https://cursor.com/marketplace/publish](https://cursor.com/marketplace/publish) using [https://github.com/constellation-works/orbit](https://github.com/constellation-works/orbit) and the `plugin/` subdirectory (Agent Plugins 1.0 `plugin.json` and `mcp.json` at the plugin root). Do not add `plugin/.cursor-plugin`.
2. Identify stale listing **2280865**, which still installs and describes `danieljhkim/orbit` at **0.5.1**. Leave that historical provenance in place; active distribution ownership is `constellation-works`.
3. Install through Cursor plugin search, not only a local `~/.cursor/plugins/local/orbit` symlink. Verify the listed version and MCP surface match this release: `npx -y @orbit-tools/cli@<version> mcp serve`.
4. If review stalls, escalate to `marketplace-publishing@cursor.com`. Do not send that mail from CI or assume a public catalog push API exists.

## Publish the Official MCP Registry record

After the GitHub Release and its matching `@orbit-tools/cli` version are public, a repository maintainer may manually dispatch the `publish-mcp-registry` workflow. It never runs from a push or tag event.

1. Confirm the release tag is published and non-draft. Confirm its `server.json`, `npm/package.json` and public npm metadata all identify `io.github.constellation-works/orbit`, `@orbit-tools/cli` and the tag version. The registry command stays `mcp serve`; it must not include `--operator`.
2. In GitHub Actions, select **publish-mcp-registry**, choose a trusted repository ref containing the workflow, and enter the explicit release tag (for example, `v0.19.0`). The workflow verifies the published, non-draft GitHub Release, resolves the tag to a commit, and checks out that commit rather than an arbitrary input ref.
3. Review the public readback step. It verifies the registry name, version, npm package and fixed `mcp serve` package arguments after publishing.

### Credentials the workflow uses

The workflow uses four credential instances across three kinds.

| Credential | Scope and rules |
|---|---|
| `MCP_REGISTRY_PAT_TOKEN` (1 instance) | Manually provisioned Actions secret for membership preflight and Registry token exchange only. Never substitute a personal `gh` credential or `TAP_GITHUB_TOKEN`, or paste it into inputs or logs. |
| `GITHUB_TOKEN` (2 instances, one per job) | Read-only Actions token. `verify-release` uses its token for Release and tag lookups; `publish` uses its token for pinned `actions/checkout` (whose `token` input defaults to `github.token`). |
| Short-lived Registry token (1 instance) | Issued by the GitHub token exchange. The publish step uses this token and nothing else. |

Only the preflight and authentication steps receive the PAT, as a step environment variable. Each script unexports it so no child inherits it. `curl` reads the membership `Authorization` header and the Registry exchange JSON body from stdin, so the PAT never appears in a child environment or process argument.

The exchange saves the short-lived Registry token in the pinned publisher's private token-file format. The publish step runs with no PAT in its environment, uses that token, and deletes the file afterwards. Run `scripts/release/test-mcp-registry-publish-workflow.sh` after any workflow edit; it checks this handoff offline with synthetic credentials.

### PAT scope, diagnostics and reruns

The preflight calls GitHub's active organization-memberships endpoint. It requires `constellation-works` membership with state `active` and role `admin` (GitHub's API value for an organization administrator).

Configure a fine-grained PAT on `constellation-works` with **Organization permissions → Members: Read-only**. It needs no write, repository-content or TAP access; `GITHUB_TOKEN` inspects the public release.

Do not broaden the PAT automatically if preflight fails. A `missing` or non-admin result means an organization administrator must correct the dedicated token's grant before another manual dispatch.

The workflow prints only the selected membership state and role. It never logs tokens, authorization headers, raw JWTs or raw authentication responses.

The workflow downloads `mcp-publisher` v1.8.1 for Linux amd64 and verifies its SHA-256 before validating metadata, authenticating and publishing. An HTTP lookup failure, invalid membership JSON or a selected membership missing its state or role prints the fixed `GitHub membership lookup failed` diagnostic.

Parser output and the response body are not logged. Login and publish failures also print fixed messages instead of the tool's output. Rerun only after fixing a failed preflight or public-readback error; npm versions and release tags are immutable.

<a id="continuous-npm-install-verification"></a>

## Verify npm installs continuously

The `smoke-npm-install.yml` workflow runs on macOS and Ubuntu weekly, on every `v*` tag and by manual dispatch. It resolves the package and exact version from the checked-out `server.json`, then runs that version through `npx`.

That exercises the npm postinstall binary download and checksum/signature verification. Next, it initializes an isolated Orbit home and workspace, and drives the metadata-declared `mcp serve` command through JSON-RPC `initialize` and `tools/list`.

The smoke runs against published artifacts, not the local package. It passes when the installed version matches any requested tag and the MCP response advertises Orbit tools. Windows is not covered; the npm proxy publishes only macOS and Linux packages.

Test the tag assertion without network access:

```bash
./scripts/release/smoke-npm-install.sh --dry-run-version-assertion
```

<a id="npm-install-smoke-two-artifacts"></a>

## Triage a red npm-install smoke

The `smoke-npm-install.yml` workflow uses two refs that can differ:

- **Workflow definition**: the ref running `smoke-npm-install.yml`—the tag on a tag push, the default branch on weekly cron, or the `--ref` on manual dispatch (`gh workflow run --ref` names the branch or tag holding the workflow file).
- **Checkout**: `inputs.tag` when set, otherwise `github.ref`. The smoke script, `server.json` and `npm/package.json` all come from this tree.

The checkout also decides the script layout: `scripts/release/smoke-npm-install.sh`, or the flat copy directly under `scripts/` on checkouts predating the `scripts/` subject folders. A `tag` run of an older release therefore uses that release's own script.

The npm version installed comes from `packages[0].version` in the checkout's `server.json`. The smoke also requires that file's top-level `version` and `npm/package.json` to match it. The workflow ref never chooses the version. When a tag is supplied, the smoke asserts the installed CLI matches it.

| Trigger | Workflow definition from | Checkout (script, `server.json`) from | npm version comes from |
|---|---|---|---|
| push of tag `vX.Y.Z` | that tag | that tag | that tag's `server.json` |
| `workflow_dispatch`, no `tag` | the `--ref` | the `--ref` | that ref's `server.json` |
| `workflow_dispatch`, `tag=vX.Y.Z` | the `--ref` | `vX.Y.Z` | `vX.Y.Z`'s `server.json` |
| weekly cron | the default branch | the default branch | that branch's `server.json` |

A green versioned smoke needs the metadata-declared npm version to be published and a checkout whose script speaks the CLI's current non-interactive contract.

### Diagnose the failure

1. Confirm `npm view @orbit-tools/cli version` equals the tag without `v`.
2. Read the failing step and the captured stdout and stderr.
3. Classify the failure:
   - Fix a script-only contract issue on `agent-main`. Verify it with the branch-side run below, which needs `agent-main`'s `server.json` to name a published version. Do not retag or publish a second npm version.
   - Fix a bad published binary, package or release asset in the next patch release. Tags and npm versions are immutable.
4. Pick a manual dispatch form below based on what the run must prove. Manual dispatch requires Actions write permission.

### Choose the right dispatch command

Every `tag=` dispatch checks out that tag's script, so none of them runs a script fix made on `agent-main`. Do not use a `tag=` dispatch after a script-only fix.

**Branch-side script check** (a script fix on `agent-main`, no tag):

```bash
gh workflow run smoke-npm-install.yml --ref agent-main
```

The definition, checkout, script and `server.json` all come from `agent-main`. This tests the branch's script against its declared npm version, and goes green only when that version is already published. If `agent-main` names an unpublished version (such as `0.60.0` before release), it fails at install before MCP checks; use another form.

**Current workflow against a published tag** (post-publish run, or a `smoke-npm-install.yml` checkout or layout fix):

```bash
gh workflow run smoke-npm-install.yml --ref agent-main -f tag=vX.Y.Z
```

The definition comes from `agent-main`, where workflow changes land first. The checkout, script, `server.json` and npm version come from `vX.Y.Z`. Because the tag's own script runs, this form does not exercise a script fix on `agent-main`.

**Rerun a tag's original run** (reproduce it as released):

```bash
gh workflow run smoke-npm-install.yml --ref vX.Y.Z -f tag=vX.Y.Z
```

The definition and checkout both come from the tag. This loads that tag's historical workflow file and never receives a workflow fix.

<a id="account-setup-one-time"></a>

## Set up release accounts and signing keys (one-time)

The `@orbit-tools` npm scope requires publish-time 2FA. Maintainers publish npm manually from their own machine and enter an OTP when prompted. No `NPM_TOKEN` secret is needed in this repository.

GitHub Releases require Actions secret `ORBIT_RELEASE_SIGNING_KEY_PEM`, a PEM-encoded private key whose public half matches [`npm/release-signing.pub`](../../npm/release-signing.pub). The release workflow signs `orbit-checksums.txt` as `orbit-checksums.txt.sig`. `install.sh`, the npm postinstall and `orbit update` verify that signature before trusting release-hosted SHA-256 values.

The same key signs `orbit-desktop-checksums.txt` for the desktop app (Orbit's Tauri dashboard shell). The app verifies that signature before offering an update. An app older than the release that first ships a successor key rejects that key's first update; update it by hand once.

Desktop release jobs run on tag pushes and candidate runs unless repository variable `ORBIT_DESKTOP_RELEASE` is exact lowercase `false` (unset or any other value, including `False`, leaves them on; backfills ignore it). Fresh tag builds and backfills build desktop bundles at the tag in `build-desktop`, while candidate runs prebuild Linux bundles without signing secrets for the tag push to reuse (and omit them when desktop is off). Linux bundles need no extra secret. The macOS bundle needs six Apple signing and notarization secrets ([RB-52](./RB-52-desktop-release.md#set-up-apple-signing-one-time)); without all six, fresh builds and backfills skip only macOS and warn which secrets are missing. With a candidate and desktop enabled, setting all six Apple secrets causes `desktop-preflight` to fail before CLI signing. In all paths, `publish-desktop` separately signs `orbit-desktop-checksums.txt` after `publish-release` succeeds (or after `build-desktop` on a backfill).

<a id="signed-release-version"></a>

### Signed release version

`orbit-checksums.txt` lists `orbit-version.txt`, a file with the release's version and a newline. After the signature check, and before anything is unpacked, run or replaced, each installer uses that entry to confirm the list belongs to the release it asked for:

| Installer | Version it expects | When the entry is missing |
|---|---|---|
| `orbit update` | The target version | Refuses |
| Bundled Bubblewrap (`orbit init`) | The running Orbit's version | Refuses |
| npm postinstall | The package version | Refuses |
| `install.sh` with `ORBIT_VERSION` | `ORBIT_VERSION` | Refuses a version after 0.62.0. For 0.62.0 and older, the unpacked program must report that version before it replaces the installed one |
| `install.sh` without `ORBIT_VERSION` | None. It downloads `orbit-version.txt`, checks it against the list, and refuses to replace a newer installed Orbit | Refuses |

Releases up to 0.62.0 have no entry. All of these, and the desktop app, also refuse a list that names a file twice. A refusal leaves the installed program as it was.

`install.sh` follows a redirect from an https address only to another https address. `file://` and plain `http://` base URLs still work when `ORBIT_INSTALL_BASE_URL` names one.

### Shipped release-signing trust sets

All four shipped trust sets currently contain only `orbit-release-key-3`, valid through `2029-12-31` and not revoked. No successor is pre-staged.

| Surface | Location |
|---|---|
| Shell installer | [`install.sh`](../../install.sh) |
| npm installer | [`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js) |
| CLI updater and bundled Bubblewrap | [`orbit-common::security::release::TRUSTED_RELEASE_KEYS`](../../crates/orbit-common/src/security/release.rs) |
| Desktop app updater | [`desktop/src/update/trust.rs`](../../desktop/src/update/trust.rs) |

[`scripts/release/check-installer-pubkey.sh`](../../scripts/release/check-installer-pubkey.sh) fails CI if any of these four disagree. Ship successor trust in all four surfaces before signing releases with that key.

Key IDs are generation labels, not dates. Installers try each known public key, then reject a matching key whose `not_after` date has passed or whose `revoked_at` field is set.

The shell and npm installers validate every record's non-empty `not_after` and `revoked_at` as exact `YYYY-MM-DD` before accepting any signature. A malformed date aborts installation; an empty date stays optional.

<a id="release-signing-key-rotation-and-revocation"></a>

## Rotate or revoke the release signing key

> **Operator custody requirement.** Keep the successor private key in custody independent from the primary. Storing both private halves together defeats the overlap window's protection.

Normal rotation uses an overlap window:

1. Generate the successor keypair offline with independent private-key custody. Add the public half to all four trust sets—`install.sh`, [`npm/scripts/install-binary.js`](../../npm/scripts/install-binary.js), [`orbit-common::security::release::TRUSTED_RELEASE_KEYS`](../../crates/orbit-common/src/security/release.rs) and [`desktop/src/update/trust.rs`](../../desktop/src/update/trust.rs)—using the same new key ID and expiry (`not_after` / npm `notAfter`).
2. Publish a release and npm package still signed by the old key, shipping both keys across all four surfaces. Keep desktop jobs on and Apple secrets present so macOS desktop updates too. Verify all four trust sets before switching signers.
3. Update `ORBIT_RELEASE_SIGNING_KEY_PEM` and [`npm/release-signing.pub`](../../npm/release-signing.pub), then cut the first release signed by the successor.
4. After the overlap window, remove the old key or set its revocation date (`revoked_at` / npm `revokedAt`) in all four trust sets.

A desktop app older than step 2's release rejects the first successor-signed update and must be updated by hand.

### Emergency revocation

Emergency revocation protects only users who upgrade, because already-published npm packages retain their embedded trust sets. Publish a patch signed by a non-revoked key, deprecate affected npm versions and announce the required upgrade.

### Override installer trust in tests or operations

Installer trust overrides are explicit trust-boundary changes. Never set both override variables together; every consumer rejects that combination as an error.

| Variable | Effect and acknowledgement | Consumers |
|---|---|---|
| `ORBIT_RELEASE_TRUSTED_KEYS_FILE` | Replaces the full key set. Requires `ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1`. | `install.sh`, npm installer and `orbit update` (same record format). |
| `ORBIT_RELEASE_PUBLIC_KEY_FILE` | Deprecated single-key override. Requires its matching acknowledgement variable (`ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE=1`). | `install.sh` and npm installer only; `orbit update` ignores it on its own. |

<a id="what-make-release-check-enforces"></a>

## Check what `make release-check` enforces

[`scripts/release/release-check.sh`](../../scripts/release/release-check.sh) runs both plugin validators, checks the canonical-skill mirror for drift, and compares these sources:

- `[workspace.package].version` in `Cargo.toml`;
- `[package].version` in `desktop/Cargo.toml`;
- `.version` in `npm/package.json`;
- `.version` in the Claude, Codex and Agent Plugins 1.0 manifests;
- the server name, package identity, launch arguments and both version fields in `server.json`;
- Cursor, Claude and Codex MCP launch pins (`npx -y @orbit-tools/cli@<version> mcp serve`, never `@latest`);
- active distribution ownership (`constellation-works` / `https://github.com/constellation-works`) on plugin authors, Codex `developerName` and `.claude-plugin/marketplace.json`;
- `npm view @orbit-tools/cli version`, when `npm` is available;
- the latest `gh release list -L 1` tag, when `gh` is available; and
- the candidate version's `CHANGELOG.md` section, which must exist, be non-empty, and stay under GitHub's 125,000-character release-body limit.

Missing `npm` or `gh` skips that remote check with a stderr note. Local Cargo, npm, plugin or registry-metadata drift always fails. It also extracts the candidate version's `CHANGELOG.md` section with [`scripts/release/changelog-release-notes.sh`](../../scripts/release/changelog-release-notes.sh), the same routine `publish-release` uses for the release notes. Task references become public merged pull request search links, and the check fails naming the cause when the section is missing, empty, or the rendered notes are 125,000 characters or longer (GitHub refuses release bodies of 125,000 characters or more). Cursor marketplace submission remains a manual post-publish step.

### Plugin install channels

| Client | Install path |
|---|---|
| Claude Code | `/plugin marketplace add constellation-works/orbit`, then `/plugin install orbit`. |
| Codex | Codex's Git marketplace commands. |
| Cursor | `~/.cursor/plugins/local/orbit` pointing at `plugin/` (`plugin.json` and `mcp.json`, Agent Plugins 1.0); public Cursor Marketplace is a manual follow-up. |

## Related references

- [RELEASING.md](../../RELEASING.md) — high-level release checklist, branch promotion policy and changelog rules
- [RB-14-qa-full-sweep.md](./RB-14-qa-full-sweep.md) — full pre-release QA sweep
- [RB-11-linux-sandbox.md](./RB-11-linux-sandbox.md) — Linux sandbox and bundled Bubblewrap fallback
- [RB-52-desktop-release.md](./RB-52-desktop-release.md) — desktop app packages, retries and Apple signing setup
