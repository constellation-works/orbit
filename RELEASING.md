---
type: context
summary: "Release checklist: versioning, bumps, tagging, CI, promotion and hotfixes"
last_validated: 2026-12-20
created_date: 2026-05-10
---

# Releasing Orbit

How to cut an Orbit release. Follow the checklist top to bottom. Plugin, npm, signing-key, and MCP Registry details live in [docs/runbooks/RB-15-release.md](docs/runbooks/RB-15-release.md).

## Branches

- `agent-main` is the dev branch. Normal releases are prepared and tagged here; hotfix releases use `main`.
- `main` is the production branch. It only receives release merges and hotfixes.
- A normal release ends with a pull request that merges the tagged release commit into `main` with a merge commit, and a check that `main` holds exactly that commit, in the same session. Hotfix fixes normally land on `agent-main` first and are cherry-picked to `main`; see the exception below.

## Before you start

You need:

- Actions secrets `ORBIT_RELEASE_SIGNING_KEY_PEM` (signs the checksum manifests) and `TAP_GITHUB_TOKEN` (pushes to `constellation-works/homebrew-tap`).
- For the macOS desktop app: the six Apple signing and notarization secrets listed in [RB-52](docs/runbooks/RB-52-desktop-release.md#set-up-apple-signing-one-time). Without all six, a release still ships the Linux desktop bundles and skips only macOS. The Linux bundles need no extra secret. Setting the repository variable `ORBIT_DESKTOP_RELEASE` to exact lowercase `false` turns the desktop jobs off for tag pushes and candidate runs (omitting desktop assets). Unset or any other value (including `False`) leaves them on. Backfills ignore it.
- npm publish rights on `@orbit-tools` with your OTP. The npm package is published by hand.
- Permission to create GitHub Releases and to push the validated release commit to `main` (or a repository admin who can make that push).

Never paste, log, or rotate these credentials in a PR.

## Versioning

Pre-1.0 semver, `0.<minor>.<patch>`. A breaking change bumps minor (`0.3.1 → 0.4.0`). Anything else bumps patch (`0.3.0 → 0.3.1`).

**Breaking:**

- Removing or renaming a CLI command or flag.
- Changing an MCP tool's input or output schema, including response shape (array → object counts).
- Removing or renaming job or activity YAML fields, or new load-time validation that rejects previously parseable input.
- Task storage or task-field enum changes that need a data migration.
- Any other `.orbit/` on-disk layout change existing workspaces can't absorb as-is (see below).
- Removing a seeded skill, activity, or job.
- Adding a field to a persisted `#[serde(deny_unknown_fields)]` type (task envelope, relation, regression classification). Older binaries, including follower hosts, refuse the new record.

**Not breaking:**

- Rejecting input that was already invalid by spec, or new guards that match documented behavior.
- MCP description-only wording changes (names, types, requiredness, and shape unchanged).
- Internal refactors, module splits, and performance changes.
- New optional fields with safe defaults, except on a persisted `deny_unknown_fields` type (above).
- Adding a `TaskDecision` variant, for readers that include the unknown-kind preservation change (`TaskDecision::Unknown`). Those readers keep unrecognised `kind` payloads verbatim across read/rewrite and treat them as absent to known-variant checks. The preservation change itself is breaking once and must be installed on every host before the first new variant ships without breaking tags; binaries from before it still fail to decode new variants.

When in doubt, ask the human in step 3. Don't promote behavior tightening to breaking on your own.

### The `breaking-change` tag and `Breaking:` notes

The lists above are the definition. Two records carry it from the task to the release:

- **`breaking-change` tag.** The implementer adds it to a task whose change is breaking, and the reviewer confirms it. A landed task with the tag makes the release a minor bump.
- **`Breaking:` note.** The task's execution summary has one line starting `Breaking:` with the migration as a phrase, for example `Breaking: orbit run ship-sweep removed -> use orbit run auto drains or orbit run ship`. It becomes the task's `### Breaking` line.

`scripts/release/release-breaking-changes.py` reads both for the landed tasks in a range. It also detects mechanical signals: a raised `SUPPORTED_SCHEMA_VERSION` or `SUPPORTED_LAYOUT_VERSION`; a command, flag or possible value gone from the CLI help goldens; a non-additive change in the MCP `tools/list` snapshot (tool or property removed or renamed, type changed, enum value removed, property newly required, or a required, enum or whole properties-map constraint relaxed inside a surviving `oneOf` branch, or an edited conditional `if` that moves previously valid input into a stricter `then` or `else` branch); a field added to a `deny_unknown_fields` type in `orbit-types` or `orbit-store`; a new `DEPRECATED_CONFIG_KEYS` entry; or a removed seeded routine, activity or job asset. The bump is **minor** when any landed task carries the tag or any signal fires, otherwise **patch**. A signal on an untagged task is listed as *detected, untagged*. The survey stops with the revision and path, without a recommendation, when the MCP snapshot exists in a commit but cannot be read or is not a tool array (or an object with a `tools` array); an absent snapshot reads as an empty catalog.

The detector can't see hidden flags, output-shape changes or new validation, so the tag is still needed for those.

### Breaking `.orbit/` layout changes

A breaking on-disk change must ship its migration in the same PR:

- **SQLite schema:** add to `MIGRATIONS` in `crates/orbit-store/src/driver/sqlite/host/schema/mod.rs` and bump `SUPPORTED_SCHEMA_VERSION` in `crates/orbit-store/src/driver/sqlite/host/ledger/status.rs`.
- **Everything else** (directories, non-SQLite state files, log and index locations, file formats): add a `LAYOUT_MIGRATIONS` entry and bump `SUPPORTED_LAYOUT_VERSION` in `crates/orbit-store/src/migrate/layout/registry.rs`.

Each entry declares `MigrationCompatibility::Additive` (older binaries can read the state and keep writing), `::ReadCompatible` (older binaries open SQLite state read-only; newer layout state requires an updated binary) or `::Breaking` (older binaries refuse and name the migration). Declare `Breaking` when unsure. The contract is in [docs/design/state-compatibility](docs/design/state-compatibility/2_design.md).

Layout migrations must be idempotent or staged (write new, then swap). They auto-apply when a workspace opens and re-run after a crash, because `state/layout.version` only advances after an entry succeeds. `orbit migrate --dry-run` lists pending migrations.

The migration makes the change survivable, not non-breaking. Still bump minor and list it under `### Breaking`.

### CHANGELOG archiving

Archiving happens only on a **major** release, so not before `1.0.0`. Until then `CHANGELOG.md` accumulates every release, however large, including `0.x → 0.(x+1).0` bumps.

On a major release:

- Move the released `## <X.Y.Z>` sections byte-for-byte into `docs/changelogs/`. Don't edit old bullets or stale task IDs. `## Unreleased` never moves.
- Keep `CHANGELOG.md` at the repo root under the same name. `scripts/release/check-changelog-style.sh` and the convention-file allowlist in `crates/orbit-core/src/app/task/paths.rs` depend on that path.
- Start the live file fresh with the new version's section and a blank `## Unreleased`.
- Link the two locations both ways.

## Release checklist

### 1. Survey commits since the last tag

```sh
git log v<prev>..HEAD --pretty='%h%x09%s' --no-merges
git log v<prev>..HEAD --pretty='%s' --no-merges | grep -oE '\[[A-Z]+-[0-9]+\]' | sort -u
scripts/release/release-breaking-changes.py --range v<prev>..HEAD
```

- `scripts/release/release-breaking-changes.py` lists the breaking candidates (tagged, or detected and untagged), decides the bump and drafts the `### Breaking` lines. Add `--json` for a machine-readable report. It reads tags and execution summaries with `orbit task show` from the checkout. It finds task IDs in commit subjects and `Orbit-Task: ID` lines anywhere in commit bodies, including squash messages. If Orbit is unavailable, or with `--offline`, task-store tags and execution summaries are missing from the report.
- Use the last tag whose version files actually match it. A recovery tag (e.g. `v0.10.1`, whose files still said `0.10.0`) is not a baseline.
- Compare the public surface with that tag, by hand. The script reads the CLI help goldens and MCP `tools/list` snapshot, but it does not diff the config keys the loader accepts or the JSON fields a command emits. It separately reports a new `DEPRECATED_CONFIG_KEYS` entry as a `deprecated-key` signal; that is evidence of a deprecation, not a diff of accepted config keys.
- For flags and config keys, compare what the parser and config loader accept. Include hidden compatibility flags and loader-accepted config keys the script misses, as well as flags or keys no longer shown in help or listed in the current-key registry. Add each actual breaking removal or rename to the step 3 candidates under [Versioning](#versioning). Under [STD-01 R35](docs/standards/STD-01-cli-surface/STD-01.md), a removed or renamed flag or key stays accepted as an alias or ignored no-op for at least one release, and each use warns while it is accepted. The warning goes to stderr and names the old spelling and its replacement where applicable. The old spelling must still be accepted with a warning at `HEAD`, or it must already have been accepted with a warning at `v<prev>` before rejection now. Fix any R35 warning-period violation before the release commit in step 8, even when the removal was intentional.
- For JSON output, compare emitted field names, types and top-level shape. A removed, renamed or retyped field, or a changed top-level shape, is breaking under [STD-01 R10](docs/standards/STD-01-cli-surface/STD-01.md). JSON output has no input field on which to apply R35's warning period; add each actual breaking change to the step 3 candidates under [Versioning](#versioning).
- For MCP, compare tool names and input schemas against `crates/orbit-cli/tests/snapshots/mcp_tools_list.json`, which covers input schemas for the default core MCP profile only. The snapshot does not capture MCP response/output shapes or non-core tools, so compare those against the previous tag separately. The script reports removed or renamed tools and non-additive input-schema changes visible in the snapshot; each actual breaking change is a step 3 candidate under [Versioning](#versioning). Do not apply R35's flag and config-key warning period to JSON fields or MCP schema changes. Fix any unintentional break before the release commit in step 8, not after the tag.
- With more than about 30 task IDs, file a read-only survey task for the release crew (`luna`) instead of looking each one up in-session. The survey lands as an artifact on that task, not as a file in `docs/`.
- The survey is for understanding and breaking-change triage, not a CHANGELOG inventory.
- Don't start the bump until in-flight delivery has landed or the human says the queue is settled.

### 2. Draft the CHANGELOG entry

The CHANGELOG is a short consumer-facing release note, not a commit log. Non-release task PRs do not edit it. An explicitly authorized release-preparation task compiles the section at release time from the survey.

Add a non-empty section at the top of `CHANGELOG.md` whose heading uses the
version from the tag without its leading `v`, followed by the release's UTC
calendar date. A stable tag such as `v1.2.3` uses
`## 1.2.3 - <YYYY-MM-DD>`. Include the full prerelease suffix when the tag has
one: `v1.2.3-rc.1` uses `## 1.2.3-rc.1 - 2026-01-01`. The stable heading
`## 1.2.3 - <YYYY-MM-DD>` does not satisfy `v1.2.3-rc.1`; the pre-tag check and
publisher look up the complete version from the tag. Then add:

1. `### Breaking`: minor bumps only. List every breaking change, one line each, with the migration in the form `X -> do Y`. Start from the script's draft: each line comes from the task's `Breaking:` note, and a `TODO` placeholder names a task that has none. Rewrite the theme and fill in every placeholder.
2. `### Highlights`: 3 to 6 user-facing features or behavior changes. If you're unsure whether something is a highlight, it isn't.

The website renders the date beside the version and keeps version-only anchors
stable. Historical headings remain frozen: `website/src/data/release-dates.json`
records the UTC dates of their matching `v<X.Y.Z>` Git tags (tagger timestamps
for annotated tags, tagged commit timestamps for lightweight tags). These
are release-tag dates, rather than a reconstructed GitHub publication time.
New releases use the date in `CHANGELOG.md`; do not add them to that historical
fallback file. The newest three releases are expanded on the website; older
notes remain available through their disclosure controls and existing anchors.

Leave out refactors, crate splits, lint fixes, dependency bumps, docs and ADR churn, release metadata, and bug fixes with no user-visible impact.

Bullet shape:

```
- **Theme**: 1–2 sentences that read in isolation. ([ORB-XXXXX])
```

- Group related tasks into one themed bullet and cite only the lead task ID. No commit SHAs.
- Aim for about 50 words. `scripts/release/check-changelog-style.sh` fails a bullet over 60 words or 3 non-blank lines.
- Migration steps, rationale, and test inventories stay in the cited task or commit. The task ID is the pointer.
- A `### Breaking` line is one line, in the form `- **Theme**: X -> do Y ([ORB-XXXXX])`, for example `- **Ship sweep retired**: orbit run ship-sweep removed -> use orbit run auto drains or orbit run ship ([ORB-XXXXX])`. No extra migration line.

The style check lints only `## Unreleased`, so you can iterate there before moving bullets into the version section. Released sections are frozen and never reflowed. The style check does not enforce the task/release boundary. When before-PR review is enabled (`review.timing = "before_pr"`), the reviewer must treat any diff touching `CHANGELOG.md` for a non-release task as an open finding, return `reject` without fixing it, and let the settle step block PR publication. The release exception requires an explicitly authorized task tagged `release` and titled `Prepare v<X.Y.Z> release`; listing `CHANGELOG.md` as a context file alone does not authorize an edit. Deliveries without before-PR review rely on the repository rule in [AGENTS.md](AGENTS.md) and after-landing review. Universal deterministic enforcement is out of scope.

### 3. Confirm breaking changes with the human

Show the script's candidate list: each task ID, its title, and its signals or its `breaking-change` tag. The human confirms the list instead of classifying from scratch. They accept, downgrade or add candidates. Don't classify autonomously.

- **Detected, untagged:** once the human confirms one, add the `breaking-change` tag to the task so the record matches the release.
- **Version:** the bump follows the script's decision unless the human overrides it. Record any override and its reason on the release task.

### 4. Bump versions

| File | Field |
|---|---|
| `Cargo.toml` | `[workspace.package].version` |
| `Cargo.lock` | `cargo update --workspace` (no third-party drift) |
| `desktop/Cargo.toml` | `[package].version` |
| `desktop/Cargo.lock` | `cargo update --workspace --manifest-path desktop/Cargo.toml` (no third-party drift) |
| `npm/package.json` | `version` |
| `server.json` | `version` and `packages[0].version` |
| `plugin/.claude-plugin/plugin.json` | `version` |
| `plugin/.codex-plugin/plugin.json` | `version` and the `mcpServers.orbit.args` pin |
| `plugin/plugin.json` | `version` |
| `plugin/mcp.json` | `@orbit-tools/cli@<version>` launch pin |
| `plugin/.mcp.json` | `@orbit-tools/cli@<version>` launch pin |

- Pins are always `npx -y @orbit-tools/cli@<version> mcp serve`, never `@latest`.
- If `crates/orbit-core/assets/skills/orbit/` changed, run `scripts/plugins/sync-plugin-skills.sh`. CI runs it with `--check` and rejects drift in `plugin/skills/orbit/`.
- Leave other `0.X.Y` strings alone (install-script comments, website task pages, the Node pin in `website/package-lock.json`).

### 5. Verify

```sh
make build
make release-check
./scripts/plugins/smoke-plugin-install.sh
./scripts/release/smoke-npm-install.sh --dry-run-version-assertion
./scripts/release/smoke-npm-install.sh --local-package-check
./scripts/release/smoke-npm-install.sh --local-binary-check target/debug/orbit
```

- `make build` must be clean. `cargo update --workspace` should re-lock only Orbit crates. Investigate any third-party movement.
- `make release-check` ([what it checks](docs/runbooks/RB-15-release.md#what-make-release-check-enforces)) fails on any local version drift, and on a missing, empty, or oversized `CHANGELOG.md` section for the candidate version. The notes check uses the same extraction as `publish-release`: the section must exist, be non-empty, and stay under GitHub's 125,000-character release-body limit (125,000 characters or more fails), so a tag the release workflow would refuse is never pushed. Before npm and the GitHub Release exist, drift against the previous remote version is expected.
- If this cycle changed a CLI the npm smoke drives (`orbit init`, `workspace init`, `mcp serve`), update `scripts/release/smoke-npm-install.sh` in the release commit. The tag-triggered smoke runs the tag's copy of the script, so a later fix can't turn it green.
- Before publication, the local package check packs and inspects the candidate without lifecycle scripts; the local binary check exercises isolated init, credential-origin rejection, explicit `ORBIT_ROOT` discovery and agent authority refusals against `make build`'s output. Neither proves the published download/signature chain. Run the default smoke after npm publication for that proof.
- If `install.sh` changed, test it locally. The release smoke fetches it from the tag.
- If this cycle changed `desktop/` or the desktop jobs, prove the Linux desktop legs before tagging: Actions → `Desktop App` → **Run workflow** on the branch you will tag. Its `Release bundle` jobs run `build-desktop`'s Linux legs (`ubuntu-22.04` x86_64 and `ubuntu-22.04-arm` arm64, the same `cargo tauri build --ci --target … -- --locked` command) and check for exactly one `.deb` and one `.AppImage` each. They upload unsigned workflow artifacts and publish nothing. The [release candidate](#9c-build-the-release-candidate) in step 9c builds the same legs from the release commit.

### 6. Create the Orbit task

```
title:  Prepare v<X.Y.Z> release
type:   chore
tags:   ["release"]
context_files:
  - file:CHANGELOG.md
  - file:Cargo.toml
  - file:Cargo.lock
  - file:desktop/Cargo.toml
  - file:desktop/Cargo.lock
  - file:npm/package.json
  - file:server.json
  - file:plugin/.claude-plugin/plugin.json
  - file:plugin/.codex-plugin/plugin.json
  - file:plugin/plugin.json
  - file:plugin/mcp.json
  - file:plugin/.mcp.json
  - file:scripts/release/smoke-npm-install.sh
  - file:scripts/plugins/smoke-plugin-install.sh
```

Acceptance criteria: Cargo (including `desktop/Cargo.toml`), npm, `server.json`, and all three plugin manifests report the new version. `Cargo.lock` and `desktop/Cargo.lock` are refreshed without third-party drift. The CHANGELOG section is in place. The npm and plugin install smokes pass.

### 7. Get human approval

Don't commit until the human approves the task (`proposed → backlog`). Then start it.

### 8. Commit and open the release PR

Keep the Cargo, npm, and `server.json` version bumps, lockfile refresh, and
any smoke update together. Stage them on a clean `agent-main`, then create the
release branch, commit there, push it and open a pull request against
`agent-main`. Each command runs only if the one before it succeeded, so a
failed commit or a rejected push stops the block before the next step. Local
`agent-main` keeps tracking `origin/agent-main`; only the release branch tracks
`origin/release/vX.Y.Z`:

```sh
release_branch=release/vX.Y.Z &&
git switch -c "$release_branch" &&
git -c user.name='<agent>' -c user.email='<agent-email>' commit \
  --author='<agent> <agent-email>' \
  -m "chore: prepare v<X.Y.Z> release [<task-id>]

<one or two sentences>" &&
git push --set-upstream origin "$release_branch" &&
gh pr create --base agent-main --head "$release_branch"
```

If the block stops before the commit succeeds, fix the cause (usually a missing staged bump) and rerun it. If `release/vX.Y.Z` already exists locally, use `git switch` in place of `git switch -c`.

If the commit succeeded, do not rerun the block. `git commit` then fails with `nothing to commit`, and a new commit would not match the SHA you may already have pushed. Run this recovery block instead. It reuses the release commit: it stops unless `HEAD` carries the release commit's subject, pushes the branch only when origin lacks it, and opens the PR only when none exists:

```sh
release_branch=release/vX.Y.Z &&
test "$(git branch --show-current)" = "$release_branch" &&
git log -1 --format=%s | grep -q '^chore: prepare v<X.Y.Z> release \[' &&
remote_ref=$(git ls-remote --heads origin "refs/heads/$release_branch") &&
remote=$(printf '%s\n' "$remote_ref" | cut -f1) &&
if [ -z "$remote" ]; then
  git push --set-upstream origin "$release_branch"
elif [ "$remote" != "$(git rev-parse HEAD)" ]; then
  echo "origin/$release_branch is at $remote, not HEAD: inspect it, do not force-push" >&2
  false
fi &&
existing=$(gh pr list --base agent-main --head "$release_branch" --state all --json number --jq length) &&
if [ "$existing" = 0 ]; then
  gh pr create --base agent-main --head "$release_branch"
else
  echo "a pull request for $release_branch already exists; check its state with gh pr view"
fi
```

A rejected push has two causes, and both blocks stop at either one without force-pushing. Ask origin whether it holds the branch with `git ls-remote --heads origin refs/heads/release/vX.Y.Z`, which must exit 0 (a failed command also prints nothing). Then read the reason Git printed with the rejection:

- **`(fetch first)` or `(non-fast-forward)` with a commit printed: a collision.** `origin/release/vX.Y.Z` already exists with other history. Run `git fetch origin` and inspect `git log origin/release/vX.Y.Z` before deciding anything. Don't force-push.
- **Any other refusal.** Git's reason names what refused the push, for example `(pre-receive hook declined)` or a ruleset message. If `ls-remote` printed nothing, origin does not hold the branch, so the refusal is not a collision and no pull request was opened. Ask the repository admin why origin refuses the release branch, then rerun the recovery block. If it printed a commit, inspect that branch as in the collision case. Don't force-push, and don't push under another name to get past the refusal.

Use the commit identity of the agent running the release. `git log` shows each agent's canonical email.

### 9. Pass checks and merge the release PR

The `agent-main` ruleset requires all four checks before merge:
`Check / Clippy / Test`, `Test shard 1/3`, `Test shard 2/3`, and
`Test shard 3/3`. Wait for all four to pass, then have a release operator
merge the PR using squash or rebase. The ruleset blocks merge commits. Do not
tag the release until the preparation PR has merged and all four required checks have passed again on the exact merged commit on `agent-main`.

### 9a. Verify the deployed candidate

Before creating a tag, the release operator records a **pass** or **hold** on
the release task. Use the merged release commit from step 9, or the merged
`main` commit for a hotfix. Repeat this step if the target commit changes.
Keep private evidence in the restricted release record.

1. **Prepare a controlled rollout.** Record the full candidate SHA, required
   CI results, previous binary digests, active worker hosts and drain settings.
   Choose a disposable workspace with a Linux owner and a macOS pull follower.
   Use dedicated test data and credentials with no publication rights.
   Once the release is complete, remove this workspace with
   [step 13](#13-remove-the-test-workspace).
   Stop admissions and let active work settle before replacing any binary.
   Check migration compatibility and prepare a recoverable state snapshot.
2. **Deploy the candidate.** Build each platform from that SHA and install
   through the guarded update path. Verify each installed digest against its
   own build manifest. Check `orbit --version` and verify that the running
   service and new workers use the installed build. Keep older workers out
   of the pool. A version number alone cannot identify a build.
3. **Run two jobs, one at a time.** Use the normal worker configuration.
   On the owner, run a small task that writes a disposable fixture, runs a
   focused test and records the result. On the follower, pull a second task,
   run its validation and confirm that the owner receives and settles the
   result exactly once. Disable automatic approval and landing for these
   jobs. Verify the intended host, build, successful leaf and parent results,
   expected output and audit record for each job. Confirm that claims and
   locks clear. An empty drain or a skipped validation does not count.
4. **Replay the highest-risk change** through the installed path. For a
   sandbox change, run a previously failing fixture and verify that a
   forbidden operation still fails. For a migration, open a disposable copy
   of the previous release's state and verify a read and write after upgrade.
   Exercise each additional affected platform before clearing it.
5. **Decide before tagging.** Hold on missing evidence, a failed check,
   unexpected retries, stale workers or incomplete settlement. Stop new
   admissions, preserve logs and investigate. Roll back only when the
   previous build can read the resulting state. Otherwise isolate the
   candidate and recover from the snapshot or ship a corrected candidate
   through this same procedure. Recheck the tag target against the tested SHA.

Record the following on the release task before proceeding to step 10.

| Evidence | Record |
|---|---|
| Candidate | Full SHA, CI links, host and installed digest for each build |
| Owner and pull jobs | Run and leaf IDs, execution hosts, outputs, settlement and cleanup |
| Risk replay | Fixture, expected and observed outcomes, evidence links |
| Decision | Pass or hold, operator, UTC time, outstanding issues and recovery state |

Passing this check does not authorize publication.

### 9b. Confirm the test jobs ran on the release commit

A push run on `agent-main` can be green without running its tests. When the same tree already passed full CI on its pull request, the change scope skips the build and test jobs, and GitHub counts a skipped job as passing. A green push run therefore does not show that the tests ran on this commit. Check the push run for the merged commit from step 9:

```sh
sha=$(gh pr view "<PR number>" --json state,mergeCommit --jq 'select(.state == "MERGED") | .mergeCommit.oid') &&
test -n "$sha" &&
run=$(gh run list --workflow ci.yml --branch agent-main --event push --commit "$sha" --limit 100 --json databaseId --jq '.[0].databaseId // empty') &&
test -n "$run" &&
gh run view "$run" --json jobs --jq '.jobs[] | select(.name | startswith("Test")) | "\(.conclusion)\t\(.name)"'
```

Every job whose name starts with `Test` (`Test build`, the three `Test shard` jobs, `Test extra partition` and the `Test partition` jobs) must read `success`. If any reads `skipped`, or the push run is missing or `cancelled`, the tests did not run on this commit. Start CI by hand on the commit and wait for it, as [Get a completed result for a chosen agent-main SHA](docs/development/hosted-ci.md#get-a-completed-result-for-a-chosen-agent-main-sha) describes for `ci.yml`. A dispatch always takes the full scope. Watch it with `gh run watch <run-id> --exit-status`, then check that its `headSha` is the release commit and that its `Test` jobs all read `success`. If `agent-main` has moved past the release commit, that section pins the commit with a `deploy-candidate/*` ref.

No push runs the Mac checks, so start them by hand on the same commit, through the same section, and wait for both to read `success`: `ci-macos.yml` and `desktop-macos.yml`. The label `mac-ci` on the preparation PR runs them earlier, but on the PR head, not on this commit. Only a completed green run on the exact commit counts, never a skipped one.

Run the full local Rust CodeQL suite once on the same commit, on Linux. Task pull requests do not run it, so this is where a release gets that check:

```sh
scripts/codeql-rust-local.sh --ram 16384 \
  codeql/rust-queries:codeql-suites/rust-security-extended.qls
```

Read that run's `results.sarif`, as the [local CodeQL runbook](docs/runbooks/RB-04-codeql-local.md#read-the-result-and-the-failures) describes. Any result holds the release until it is repaired, or a person records why it is not a defect. A failed, interrupted or incomplete run also holds it. If the release commit changes, run it again on the new one.

Record the run links, the `Test` and Mac results, and the CodeQL commit, bundle version and result in the candidate row of the step 9a record. Do not start step 10 while any `Test` job or Mac check is skipped, or without that CodeQL result.

### 9c. Build the release candidate

A tag push used to build for 50 to 90 minutes before it could publish. A release candidate does that work first, so the tag run only checks, signs and publishes. It is optional: a commit without a candidate builds in the tag run.

A candidate builds only the commit it is started on. So once 9b holds, start it on `agent-main` while the release commit is its head, for that commit and its version, then wait for it:

```sh
release=$(gh pr view "<PR number>" --json state,mergeCommit --jq 'select(.state == "MERGED") | .mergeCommit.oid') &&
test -n "$release" &&
gh workflow run release.yml --ref agent-main -f candidate_version=<X.Y.Z> -f candidate_commit="$release"
```

```sh
gh run list --workflow release.yml --branch agent-main --event workflow_dispatch --limit 5 --json databaseId,displayTitle,status,conclusion
```

```sh
gh run watch <run-id> --exit-status
```

The run is titled `release candidate <X.Y.Z> <commit>`. `candidate_commit` guards against starting on the wrong commit: a run whose head is another one stops in `Plan release` and builds nothing. The run builds the four CLI archives, the bundled Bubblewrap and — unless `ORBIT_DESKTOP_RELEASE` is exact lowercase `false` — the Linux desktop bundles, runs each archive on its own platform, and keeps every file with its digest in the `orbit-release-candidate` artifact. If a candidate desktop build fails, `record-candidate` does not run and the run produces no usable candidate. It holds no signing or publishing secret and publishes nothing. `install.sh` requires a signature, so it first runs on these files in the tag run.

GitHub keeps the artifact for 14 days, or less where the repository's retention limit is shorter.

**Never re-run a candidate run, and never re-run its failed jobs.** A candidate counts only from its first attempt. To retry, start a new one with the same inputs; when at least one matching run exists on `agent-main`, the tag run reads only the newest run started on `agent-main` for the commit. If the only matching run for the commit was started on another branch, the tag run selects it and refuses its branch instead of building fresh; recover by starting a new candidate on `agent-main` or deleting the matching off-branch run(s) before re-running the tag run (see [§10](#10-tag-and-publish)).

Do not build a candidate when:

- `agent-main` has moved past the release commit. Skip dispatch; a tag with no candidate builds normally. If you already started a candidate and it failed this check, follow [§10](#10-tag-and-publish) for a failed candidate before tagging.
- Desktop releases are on and all six Apple secrets are set. A candidate holds no signed macOS bundle, so the tag run would refuse it.

### 10. Tag and publish

With a candidate, do these in order: confirm that the newest candidate run for the release commit is green, tag, then watch the tag run. Its `Plan release` job logs `source=candidate` when it takes those files and `source=build` when the commit has no candidate.

The tag run takes a candidate only when all of these hold:

- the same commit and version as the tag;
- a `release.yml` run started by hand on `agent-main`, on its first attempt, completed and successful;
- the run was started on the tagged commit itself;
- its artifact is present and unexpired, and every file has its recorded digest;
- it holds exactly the release assets, with the Bubblewrap and libcap sources the tagged build script pins by name and hash;
- it recorded the same desktop choice (`ORBIT_DESKTOP_RELEASE`) as the tag run sees.

It then writes and signs the checksum manifest over exactly those files, runs `verify-install` on every target and publishes. A candidate for the commit that only half fits stops the run before anything is signed, and the message names what does not fit. The run also stops when it cannot list every release run, because only a complete list shows that the commit has no candidate. Files of a candidate and of a new build are never mixed.

The macOS desktop bundle is signed and notarized, so no candidate holds it. A tag run that has a candidate and would build macOS therefore stops in `Plan desktop bundles`, before anything is signed. A desktop backfill is not affected.

If the tag run stops at a candidate:

- **Still running:** wait for it, then **Re-run all jobs** on the tag run.
- **List of runs not certain to be complete:** **Re-run all jobs**.
- **Failed, expired, wrong-branch or otherwise unfit:** either start a new candidate on `agent-main`, wait for it and re-run all jobs, or delete every matching candidate run for the commit (`gh run delete <run-id>`, including any off-branch dispatch when no `agent-main` run exists) and re-run all jobs, which builds as a release without a candidate does.
- **Apple secrets set:** delete every candidate run for the commit and re-run all jobs.

After the PR merges, tag its merge commit on `agent-main`. This keeps the tag
on the preparation commit even if later development commits reach the branch:

```sh
release=$(gh pr view "<PR number>" --json state,mergeCommit --jq 'select(.state == "MERGED") | .mergeCommit.oid') &&
test -n "$release" &&
git fetch origin &&
git merge-base --is-ancestor "$release" origin/agent-main &&
./scripts/release/changelog-release-notes.sh "<X.Y.Z>" --commit "$release" >/dev/null &&
git tag -a v<X.Y.Z> "$release" -m "v<X.Y.Z>

See CHANGELOG.md. Highlights:
- ...
- N breaking changes (...)" &&
git push origin v<X.Y.Z>      # the merged PR is already on origin, so CI resolves the tag
```

The shared preflight reads the selected commit, independent of the worktree, and rejects missing or blank notes and sections of 125,000 characters or more. Release preparation PR checks also validate their candidate notes. Tags are always annotated. Keep the message short, because the CHANGELOG is the source of truth.

1. Watch the [release workflow](#release-ci) in Actions.
2. Once the GitHub Release exists, publish npm from the release commit:

   ```sh
   cd npm && npm publish --access public    # prompts for the OTP
   ```

   Keep this gap short, because plugin installs can't fetch the pinned version until npm has it.
3. Re-run Actions → `smoke-npm-install` → **Run workflow** with the release tag in the `tag` input. The tag-triggered run usually fails because npm didn't have the version yet. This post-publish run must be green.
4. Optionally publish the MCP Registry record ([runbook](docs/runbooks/RB-15-release.md#publish-the-official-mcp-registry-record)).

### 10b. Promote to `main`

After release CI is green, promote the tagged commit to `main` through a pull request. `main` takes changes only through pull requests, so this step never pushes `main` directly. Run the gate first. It pushes one branch, at the tagged commit, and nothing else:

```sh
git fetch origin &&
tag=v<X.Y.Z> &&
release=$(git rev-parse --verify "refs/tags/${tag}^{commit}") &&
git merge-base --is-ancestor "$release" origin/agent-main &&
merged=$(git merge-tree --write-tree origin/main "$release") &&
test "$(printf '%s\n' "$merged" | sed -n '1p')" = "$(git rev-parse "${release}^{tree}")" &&
git push origin "${release}:refs/heads/promote/${tag}"
```

The gate checks that the release is on `agent-main`, and that merging `main` into the release yields exactly the release's tree. So `main` holds nothing the release lacks. `git merge-tree --write-tree` needs Git 2.38 or later.

Then run `gh pr create --base main --head promote/v<X.Y.Z>`, and have a release operator merge the PR with **Create a merge commit**, as described below. [10c](#10c-confirm-main-and-agent-main-agree) checks the result.

Before merging, expect the `CI` workflow to pass on the pull request, including `Check / Clippy / Test`, the test jobs, `CI guardrails`, `CI QA guardrails` and `Apple target check`. `Docs guards` is skipped. Read these results yourself, whatever the ruleset requires, and treat a red one as a real failure.

`CI guardrails` runs all its usual guards, with a different base for two of them. The source-style diff and removed-code-identifier guards compare against the tagged commit itself, not `main`. Against `main` they would judge the whole release as one new change, although its commits passed them on `agent-main`. Source-style rules that cover the whole tree still apply. The job log says which base they used, in a line that starts `ci-guardrails: this pull request into main promotes v<X.Y.Z>`. Without that line, the head is not a release tag's commit on `agent-main`: check what you pushed.

Every other guard keeps its usual base. In particular, the removed-dashboard-label guard still compares against `main`, so a finding from it covers the whole release.

GitHub shows this pull request as `BLOCKED` by design, even when every check is green. The ruleset `main-branch` protects `main`: it blocks deletion and force pushes, restricts updates of `main` to one account, allows only merge commits, asks for zero approving reviews, asks for CodeQL results (security alerts high or higher, other alerts errors) and for code quality results without errors. One account may always bypass it. The ruleset has no required status checks, so `BLOCKED` does not mean a red check, and passing checks do not clear it for anyone else. Only the release operator on that account can merge the promotion pull request. Anyone else who sees `BLOCKED` should hand the pull request to that operator rather than rerun checks. Read the ruleset with `gh api repos/constellation-works/orbit/rules/branches/main`.

Before merging, confirm the two results that decide it: the pull request's `CI` workflow, as above, and the post-publish `smoke-npm-install` run that [step 10](#10-tag-and-publish) requires, which must be green on the tagged commit. The tag-triggered smoke run that failed before npm had the version stays visible as a red check on that commit. An earlier red smoke run does not count. When both results are green and the pull request still shows `BLOCKED`, that is expected: open the merge menu, choose **Create a merge commit**, tick the box for bypassing the rules where GitHub offers it, and merge. The ruleset refuses squash and rebase merges, so the merge commit is the only method that lands. Never merge over a red `CI` or smoke result, even though the bypass would allow it.

Promote the tagged commit, never the `agent-main` tip. The tag is the commit that release CI and the artifacts validated. Development work that landed on `agent-main` after the tag was cut has not been through those checks, so it waits for the next release. v0.50.0 is the exception: it promoted the tip at promotion time (`da9501ec7a`, nine commits past its tag).

Why a merge commit: `main`'s ruleset requires a pull request and refuses non-fast-forward pushes, so a direct push cannot move `main`. The merge commit keeps the tagged commit reachable from `main` as the PR's second parent. Squash and rebase merges rewrite the SHA, so they drop that link; never use them for a promotion. `agent-main` never receives the merge, so it needs no back-merge and keeps its no-merge-commits ruleset. Restoring fast-forward promotion needs a ruleset and history change by a repository admin. Until that happens, this is the flow.

If the gate stops, nothing is pushed. A failed `is-ancestor` means the tag is missing or not on `agent-main`: find out why first. A failed merge-tree command can signal conflicts or another Git error; inspect it, resolve any conflicts on `agent-main`, and tag a new release. For hotfix conflicts, stop and see [Promoting the first release after a hotfix](#promoting-the-first-release-after-a-hotfix). A failed tree test means `main` holds content the release lacks, such as pending hotfix release bookkeeping or, in the main-first exception, an unbackported [hotfix](#hotfix-flow). Complete the appropriate back-port first. Don't force-push anything.

#### Promoting the first release after a hotfix

After a hotfix release, the gate's merge-tree step conflicts even when the hotfix bookkeeping is already back-ported. The three-way base is the previous promotion, and since then `main` moved to the hotfix version while the tag moved to the new one, on the same version and CHANGELOG lines. Another release commit on `agent-main` keeps that merge base, so the following tag conflicts on those lines too. Inspect both the conflicted paths and the changes in the merged tree:

```sh
if merged=$(git merge-tree --write-tree --name-only origin/main "$release"); then
  :
else
  status=$?
  [ "$status" -eq 1 ] || false
fi &&
tree=$(printf '%s\n' "$merged" | sed -n '1p') &&
git cat-file -e "${tree}^{tree}" &&
echo 'Conflicted paths:' &&
printf '%s\n' "$merged" | sed '1d; /^$/,$d' &&
echo 'Merged-tree differences:' &&
git diff --no-renames --name-only "$release" "$tree"
```

Use these lists only to diagnose the conflict. When every conflicted path and every merged-tree difference is a version file, a lockfile or `CHANGELOG.md`, continue with [Align bookkeeping, then promote the tag](#align-bookkeeping-then-promote-the-tag). Any other path means `main` holds content the release lacks, or the tag is missing a back-port: stop and back-port that path. The promotion pull request still carries the tagged commit.

#### Align bookkeeping, then promote the tag

Run this only after the diagnostic above, in a clean checkout and a shell that may exit on failure. Alignment needs Git 2.43 or later for `merge-tree -X`, unlike the normal promotion gate's Git 2.38 requirement. If strategy options are unavailable, upgrade Git and rerun the alignment. Confirm the tag's `CHANGELOG.md` already contains the hotfix section. The script refuses a conflict outside the [version bump table](#4-bump-versions) and `CHANGELOG.md`. It also refuses when preferring the tag on the remaining conflicts would not reproduce the tag's tree, which is what a main-only change or an unbackported hotfix looks like. It then branches from `main`, copies the conflicted paths from the tag, and pushes `align/v<X.Y.Z>` only when a normal merge of that branch with the tag is clean and the merge tree equals the tag.

```sh
set -eu
git fetch origin
tag=v<X.Y.Z>
release=$(git rev-parse --verify "refs/tags/${tag}^{commit}")
git merge-base --is-ancestor "$release" origin/agent-main
if ! git merge-tree --write-tree -X theirs origin/main origin/main >/dev/null; then
  printf '%s\n' 'cannot use merge-tree strategy options; upgrade to Git 2.43 or later and retry' >&2
  exit 1
fi
set +e
merged=$(git merge-tree --write-tree --name-only origin/main "$release")
status=$?
set -e
if [ "$status" -eq 0 ]; then
  printf '%s\n' 'merge is already clean; use the normal promotion gate' >&2
  exit 1
fi
[ "$status" -eq 1 ]
conflicts=$(printf '%s\n' "$merged" | sed '1d; /^$/,$d')
[ -n "$conflicts" ]
while IFS= read -r path; do
  [ -n "$path" ] || continue
  case "$path" in
    CHANGELOG.md|Cargo.toml|Cargo.lock|desktop/Cargo.toml|desktop/Cargo.lock|npm/package.json|server.json|plugin/.claude-plugin/plugin.json|plugin/.codex-plugin/plugin.json|plugin/plugin.json|plugin/mcp.json|plugin/.mcp.json)
      ;;
    *)
      printf 'refusing non-bookkeeping conflict: %s\n' "$path" >&2
      exit 1
      ;;
  esac
done <<EOF
$conflicts
EOF
set +e
resolved=$(git merge-tree --write-tree -X theirs origin/main "$release")
resolved_status=$?
set -e
if [ "$resolved_status" -ne 0 ]; then
  printf '%s\n' 'bookkeeping conflicts do not resolve to the tagged tree' >&2
  exit 1
fi
if [ "$(printf '%s\n' "$resolved" | sed -n '1p')" != "$(git rev-parse "${release}^{tree}")" ]; then
  printf '%s\n' 'bookkeeping conflicts do not resolve to the tagged tree' >&2
  exit 1
fi
git switch -c "align/${tag}" --no-track origin/main
while IFS= read -r path; do
  [ -n "$path" ] || continue
  if git cat-file -e "${release}:$path"; then
    git checkout "$release" -- "$path"
  else
    git rm -f -- "$path"
  fi
done <<EOF
$conflicts
EOF
git commit -m "chore: align release bookkeeping with ${tag} before promotion"
merged=$(git merge-tree --write-tree HEAD "$release")
if [ "$(printf '%s\n' "$merged" | sed -n '1p')" != "$(git rev-parse "${release}^{tree}")" ]; then
  printf '%s\n' 'aligned merge tree does not equal the tagged tree' >&2
  exit 1
fi
git push origin "HEAD:refs/heads/align/${tag}"
```

Open a pull request from `align/v<X.Y.Z>` into `main` and merge it with a merge commit. This commit is the bookkeeping alignment, not a release, so leave it untagged. In the same session, run the [10b](#10b-promote-to-main) gate and merge `promote/v<X.Y.Z>` with **Create a merge commit**. [10c](#10c-confirm-main-and-agent-main-agree) then requires `origin/main^2` to be the tagged commit and `main`'s tree to equal that commit. That merge joins the histories, so later releases use the normal gate.

`-X theirs` prefers the tagged commit, the second argument, on content conflicts. The script pushes nothing when the checks fail.

### 10c. Confirm `main` and `agent-main` agree

Do this in the same session, after the PR merges:

```sh
git fetch origin &&
promoted=$(git rev-parse --verify 'origin/main^2') &&
test "$promoted" = "$(git rev-parse --verify 'refs/tags/v<X.Y.Z>^{commit}')" &&
git merge-base --is-ancestor "$promoted" origin/agent-main &&
git diff --quiet "$promoted" origin/main &&
echo "promoted $promoted"
```

`origin/main^2` is the PR head that the merge brought in. The check passes when that commit came from `agent-main` and `main`'s tree is exactly its tree. For a release, `promoted` must equal the tagged commit, `git rev-parse "refs/tags/${tag}^{commit}"`. A different commit means the wrong head was merged: stop and tell the operator. Don't force-push `main`.

Nothing printed means `main` holds content the promoted commit lacks, possibly hotfix release bookkeeping or, in the main-first exception, the fix itself. Don't revert `main` or force-push either branch. Complete the appropriate back-port to `agent-main` ([hotfix flow](#hotfix-flow), step 4). The next promotion's gate refuses until that lands.

`agent-main` may be ahead of `main` by development commits landed since the tag; that is expected. `main` never becomes an ancestor of `agent-main`: each promotion merge is a commit `agent-main` lacks, so an ancestry check cannot pass. The tree check above is what confirms `main`.

The `agent-main` ruleset is a repository ruleset (Settings → Rules), not classic branch protection. It blocks deletion and merge commits and requires the `Check / Clippy / Test` and `Test shard 1/3`, `Test shard 2/3`, and `Test shard 3/3` checks before merge. A failing required check blocks merge of its PR, whatever its cause. Read it with `gh api repos/constellation-works/orbit/rules/branches/agent-main`. If `agent-main` goes missing from origin, an admin restores it with `git push origin origin/main:refs/heads/agent-main` and checks the ruleset again.

The merge gate stays the same either way. What changes is who repairs the failure. Compare the failed check with the newest `agent-main` run of the same workflow (`gh run list --branch agent-main`, then `gh run view <run-id> --log-failed`). If the same check fails there with the same error, it is a confirmed shared-base failure. Otherwise it is candidate-caused, and you treat it that way until the base shows the same error.

- **Candidate-caused:** commit the repair to the release branch, push it, and wait for all four checks to pass on the new head. Orbit's [PR auto-fix](docs/config/27-pr-repair.md#pr-auto-fix-repairs) can repair such a failure on the PR branch when Orbit watches the PR.
- **Confirmed shared-base failure:** do not change the release branch to get past it. Land the repair on `agent-main` in its own PR, then update the release branch onto the repaired tip and push, so the four checks run again. A release PR that Orbit watches holds with a `base_red` reason and runs no repair agent until the base's check passes. That hold is not a pass.

`qa-sweep` validates recent changes by hand and does not triage CI results, so the release operator owns each failed check until the PR merges.

### 11. Mark the Orbit task done

Set `status: done`, `implemented_by: <agent>`, and an `execution_summary` with the commit SHA and tag. The next release finds it by the `release` tag.

### 12. Cursor marketplace listing

Publishing a release does not update Cursor's curated marketplace, and there is no push API. After the tag and npm version exist:

1. Submit or update the listing at <https://cursor.com/marketplace/publish> using `https://github.com/constellation-works/orbit` and the `plugin/` subdirectory. Don't add `.cursor-plugin`. The stale listing **2280865** (`danieljhkim/orbit` at 0.5.1) stays as-is.
2. Install through Cursor plugin search and check the version and the `npx -y @orbit-tools/cli@<version> mcp serve` pin. If review stalls, email `marketplace-publishing@cursor.com` yourself, never from CI.
Details are in the [runbook](docs/runbooks/RB-15-release.md#cursor-marketplace-listing).

### 13. Remove the test workspace

Once the release is complete, remove the disposable workspace from [step 9a](#9a-verify-the-deployed-candidate), in this order. In the commands, replace each `<trial-...>` value with the trial's own full name or path, never a pattern. Use `orbit workspace list --all` to find the workspace ID on each machine, including the pull follower.

1. **Save the records.** The release operator saves the records of the trial on the release task. Do this first, because the later parts delete the trial's tasks.
2. **Stop the test dashboard.** The release operator presses Ctrl-C in its terminal, or runs `kill <trial-dashboard-pid>` with the process ID of that dashboard. Don't stop processes by name, which can also stop a dashboard in real use.
3. **Remove the workspace from Orbit.** The operator does this, first on the follower, then on the owner. On each machine, this removes the trial's registration only:

   ```sh
   cd "<trial-folder>" &&
   ORBIT_OPERATOR=1 orbit workspace remove "<trial-workspace-id>"
   ```

   Run it from inside a project folder, such as the trial's. From the home folder it fails with `is the global Orbit root, not a workspace`.
4. **Delete the folder and the task store.** `orbit workspace remove` leaves both behind. The task store is the workspace's folder under `tasks/workspaces` in the global Orbit folder (`~/.orbit` by default). On both machines, the release operator first lists the two folders:

   ```sh
   ls -d -- "<trial-folder>" "$HOME/.orbit/tasks/workspaces/<trial-workspace-id>"
   ```

   Check that both names are the trial's. If `orbit workspace remove` reports a different path after `Kept task store at`, verify that path and use it in place of the default below. Then delete the trial's folder and its task store:

   ```sh
   cd "$HOME" &&
   rm -rf -- "<trial-folder>" &&
   rm -rf -- "$HOME/.orbit/tasks/workspaces/<trial-workspace-id>"
   ```

## Release CI

Pushing a `v*` tag runs `.github/workflows/release.yml`:

| Job | What it does |
|---|---|
| `plan` | Says whether the run publishes, builds a [release candidate](#9c-build-the-release-candidate) or backfills desktop bundles. For a tag push it takes a fitting candidate, builds when the commit has none, and stops on one that only half fits (`scripts/release/release_candidate.py`) |
| `build-candidate-desktop` / `candidate-install` / `record-candidate` | Candidate runs only: the Linux desktop legs without signing secrets, each CLI archive run on its platform, and the record of every file's digest |
| `build-release` | `cargo build -p orbit-cli --release --locked` for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu`; the x86_64 macOS binary is cross-compiled on `macos-15` and checked with `lipo` |
| `build-bundled-bwrap` | Builds the static bundled Bubblewrap per architecture in a digest-pinned Alpine image and uploads it with its sources and recipe |
| `prepare-release` | Requires all CLI archives, installer and Bubblewrap assets, writes `orbit-version.txt` (the tag's version, so the signed list names its release), then signs the checksum manifest. For a candidate run, it verifies the candidate and stages its prebuilt Linux desktop bundles (when desktop is enabled) instead of rebuilding them. [Every installer checks that entry](docs/runbooks/RB-15-release.md#signed-release-version) |
| `verify-install` | Installs the signed candidate on all four native targets, including running the x86_64 macOS candidate on `macos-15-intel`, and checks the packaged version and the signed `orbit-version.txt` entry against the tag |
| `publish-release` | Rechecks the signature, checksums and tag commit, then creates the release with the tagged `CHANGELOG.md` section for its version as the notes. It refuses a missing or empty section, or one of 125,000 characters or more. Retries refuse an existing release. |
| `desktop-preflight` | Checks the six Apple secrets and plans the desktop build. Linux is always in the plan. macOS is added only when every secret is present; otherwise the run shows a warning naming the missing ones. Turns the desktop jobs off on tag pushes when `ORBIT_DESKTOP_RELEASE` is exact lowercase `false` (unset or any other value leaves them on; backfills ignore it). On a tag push reusing a candidate, if desktop is enabled and all six Apple secrets are set, `desktop-preflight` fails before `prepare-release` and blocks CLI signing and publication |
| `build-desktop` | For fresh tag builds and manual backfills only: runs `cargo tauri build` in `desktop/` at the tag to make the `.deb` and `.AppImage` for Linux x86_64 and arm64, and, when the secrets are present, a signed, notarized universal macOS `.dmg`. Skipped when reusing a candidate |
| `publish-desktop` | Separately writes `orbit-desktop-version.txt`, signs `orbit-desktop-checksums.txt` over it and the bundles being attached, and uploads them. On a fresh tag build, it runs after `publish-release` and every planned `build-desktop` leg succeed; when reusing a candidate, it runs after `publish-release` using the candidate's staged Linux bundles (`build-desktop` is skipped); on a backfill, it runs after `build-desktop` against the existing release. A failed Linux leg stops it; a macOS leg the preflight left out does not. Tag pushes, manual backfills, and reruns for the same tag attach one at a time: the publisher already uploading finishes, and a different tag stays independent |
| `bump-homebrew-tap` | Updates `Formula/orbit.rb` in `constellation-works/homebrew-tap` (macOS only; Linux uses `install.sh`) |
| `smoke-install-macos` / `smoke-install-ubuntu` | Installs from the tag's `install.sh` and runs `orbit --version` |
| `smoke-install-ubuntu-2204-bundled-bwrap` | Removes host Bubblewrap on Ubuntu 22.04 to reach the installer fallback, then checks the bundled binary is installed and passes the capability probe |

A release that shipped without desktop bundles, such as v0.29.0, can get its missing desktop assets afterwards from the workflow's manual run: Actions → `release` → **Run workflow**, with `tag` set to the existing release tag. It runs `plan` and then the desktop jobs (`desktop-preflight`, `build-desktop`, `publish-desktop`) with no CLI jobs, builds the tag's source with the current workflow, and attaches missing assets under the same rules. It refuses a tag without a GitHub Release, and it ignores `ORBIT_DESKTOP_RELEASE`. See the [runbook](docs/runbooks/RB-15-release.md#desktop-backfill).

npm isn't published from CI. The separate `smoke-npm-install.yml` workflow runs weekly, on every tag, and on demand.

Common failures:

- **`--locked` build fails:** `Cargo.lock` wasn't refreshed. Fix it in the next patch.
- **Homebrew step fails:** `TAP_GITHUB_TOKEN` expired, or tap branch protection rejected the push.
- **Desktop job fails:** depends on which path ran. On a fresh tag build or backfill, `build-desktop` and `publish-desktop` failures never block CLI publication (a fresh tag's CLI release does not wait on them; a backfill updates an existing release). On a candidate run, a failed `build-candidate-desktop` job prevents `record-candidate` from recording a usable candidate. On a tag push reusing a candidate, a candidate-specific `desktop-preflight` failure — such as desktop enabled with all six Apple secrets set — stops `prepare-release`, `verify-install` and `publish-release`, blocking CLI signing and publication until resolved. Desktop checksums are signed separately in `publish-desktop`, after `publish-release` succeeds (or after `build-desktop` on a backfill). A missing Apple secret skips only the macOS leg, and the preflight's warning names it. An expired certificate or a revoked app-specific password shows up as a signing or notarization error. Fix a broken secret and re-run the failed jobs: `publish-desktop` adds only missing assets, hashing downloaded published bundles even if a rebuild differs. It uploads the checksum manifest and signature last; a complete retry verifies them without uploading again. Conflicting metadata from an older partial upload requires a new release rather than replacement assets. A release that published a Linux-only manifest can't gain a macOS bundle later, because that is a manifest conflict by design: macOS ships in the next release. Tag pushes, backfills, and reruns of the same tag share one queue, so a later attempt waits for the publisher already uploading and then applies that conflict check before it adds a disk image. A version mismatch means `desktop/Cargo.toml` wasn't bumped, so fix it in the next patch.
- **Installer smoke fails:** there's a regression in the tagged `install.sh`.
- **npm smoke red after publish:** either the tagged script speaks an old CLI contract, or the published artifact is bad. Triage with the [runbook](docs/runbooks/RB-15-release.md#npm-install-smoke-two-artifacts). Fix a script-only problem on `agent-main` without a patch release, and don't re-dispatch the old tag after the script has moved on.

## When something goes wrong

Tags, GitHub Releases, and npm versions are immutable. Fix forward.

- **Tag on the wrong commit:** don't move it. Cut the next patch.
- **Release CI failed after tagging:** leave the tag. Re-run the job from Actions if it was an infrastructure failure. Otherwise, fix it in the next patch.
- **A breaking change is missing from the CHANGELOG:** note it in the next release's section. Don't rewrite the old one.
- **Never** force-update a tag, overwrite a release asset, or republish an npm version.

## Hotfix flow

Use this for a critical fix on a released `main` that can't wait for the next cycle. `main` takes changes only through pull requests, so every step below lands through one.

1. Land the smallest fix on `agent-main` through a normal PR with full review and CI. Record the landed commit SHA.
2. Cherry-pick that landed commit onto a hotfix branch cut from the fetched `main`:

   ```sh
   git fetch origin &&
   git checkout -b hotfix/<slug> origin/main &&
   git cherry-pick <fix-commit>
   ```

   Resolve any cherry-pick conflicts on the hotfix branch and say so in the PR body. Push the branch and open a PR against `main`.
3. Cut a patch release from `main`: run checklist steps 1–7 on a checkout of the updated `origin/main`, then use the following in place of steps 8–10. Stage the version bump and CHANGELOG section on the clean `main` checkout, and open their PR against `main`:

   ```sh
   release_branch=release/vX.Y.Z &&
   git switch -c "$release_branch" &&
   git -c user.name='<agent>' -c user.email='<agent-email>' commit \
     --author='<agent> <agent-email>' \
     -m "chore: prepare v<X.Y.Z> hotfix release [<task-id>]" &&
   git push --set-upstream origin "$release_branch" &&
   gh pr create --base main --head "$release_branch"
   ```

   Wait for the required checks and have a release operator merge the PR with **Create a merge commit**. Run [step 9a](#9a-verify-the-deployed-candidate) on the merged SHA. Only after it passes, check that the tested commit is on the fetched `main` and tag it. The preflight comes from fetched `agent-main`, which must contain the approved checker with `--commit`; the released `main` checkout may not have it yet. The checker reads notes from the merged commit, not from either checkout:

   ```sh
   release=$(gh pr view "<PR number>" --json state,mergeCommit --jq 'select(.state == "MERGED") | .mergeCommit.oid') &&
   test -n "$release" &&
   git fetch origin &&
   git merge-base --is-ancestor "$release" origin/main &&
   checker=$(git show origin/agent-main:scripts/release/changelog-release-notes.sh) &&
   bash -c "$checker" -- "<X.Y.Z>" --commit "$release" >/dev/null &&
   git tag -a v<X.Y.Z> "$release" -m "v<X.Y.Z> hotfix release" &&
   git push origin v<X.Y.Z>
   ```

   Follow step 10's publication checks after pushing the tag. Skip 10b and 10c for this hotfix release, which is already on `main`; back-port the bookkeeping next.
4. Back-port only the release bookkeeping (version bump, lockfiles and CHANGELOG section) to `agent-main` before the next promotion; the fix is already there. If the release preparation commit contains only bookkeeping, cherry-pick that commit (the PR head, not the merge commit):

   ```sh
   git fetch origin &&
   slug=<slug> &&
   git checkout -b "backport/$slug" origin/agent-main &&
   git cherry-pick <bookkeeping-commit> &&
   git push origin "backport/$slug"
   ```

   If the hotfix branch combined fix and bookkeeping, instead prepare a commit containing only the release bookkeeping on `backport/<slug>`. Open an ordinary PR into `agent-main` and merge it with squash or rebase. Review the diff to ensure no fix or unrelated development is included. Resolve conflicts on the back-port branch; don't force-push.

5. Don't rebase agent branches onto the new tip. If the 10b gate later reports a conflict on version files, lockfiles or `CHANGELOG.md`, leave `agent-main` unchanged and follow [Promoting the first release after a hotfix](#promoting-the-first-release-after-a-hotfix). The hotfix release and the next release both bump those files; editing them on `agent-main` would promote a commit other than the tag. If a conflict or a merged-tree difference is any other file, stop and back-port it.

### Exception: main first

Use this only when `agent-main` is red or the fix cannot wait for its review. Branch `hotfix/<slug>` from fetched `origin/main`, make the smallest fix, and open a PR to `main` stating why the exception is needed. Cut and tag the patch release as in step 3. Then back-port the full fix and release bookkeeping before the next promotion. Fetch first, since local `main` can be stale:

```sh
git fetch origin &&
slug=<slug> &&
git checkout -b "backport/$slug" origin/agent-main &&
git merge --squash origin/main &&
git commit -m "fix: back-port $slug from main" &&
git push origin "backport/$slug"
```

Resolve conflicts on the back-port branch. Review the staged changes, then open a PR into `agent-main` and merge with squash or rebase. This squash brings in changes on `main` since the common ancestor without a merge commit; verify the diff before committing. Don't force-push.
