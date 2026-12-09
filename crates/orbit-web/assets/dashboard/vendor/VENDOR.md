# Vendored dashboard JavaScript

The dashboard self-hosts two third-party libraries as checked-in files
(`purify.min.js`, `marked.umd.js`) in this directory. They are compiled into
`orbit-web` and served from `/static/vendor/` under the dashboard CSP
(`script-src 'self'`).

| Record | Role |
| --- | --- |
| [`vendor-manifest.json`](vendor-manifest.json) | Library name, exact version, upstream URL, npm tarball, any local patch, SHA-256 of the checked-in bytes, refresh command |
| [`package.json`](../package.json) / [`package-lock.json`](../package-lock.json) (dashboard root) | npm identity so GitHub's dependency graph, Dependabot, and security alerts can see the pins |

Do not edit the minified blobs by hand.

## Refresh

1. Set new **exact** versions in `package.json` (`dependencies`; no `^` / `~`).
2. From the repository root run `./scripts/dashboard/refresh-dashboard-vendor.sh`.
   That recopies the npm dist files named in the manifest, rewrites SHA-256
   digests and version fields, and refreshes the lockfile.
   Before copying an asset, it validates every tarball member and reads the
   requested regular file directly without extracting the archive. Absolute
   paths, parent traversal, links and special files cause the refresh to fail
   on every supported Python version.
   The blobs, manifest and lockfile are staged, checked together by
   `check-dashboard-vendor.py`, and only then published in blob,
   manifest, lockfile order. The outcome depends on when the refresh
   fails. Any failure before publication leaves the working tree
   untouched. Tarball validation and missing-asset failures identify the
   error, for example `has unsafe member <member>` or `is missing
   <asset>`; these messages do not use the unchanged suffix. Lockfile
   generation and staged-guard failures end with `vendor blobs, manifest
   and lockfile are unchanged`. A failure during
   publication rolls back every record already replaced and ends with
   `publication failed (<cause>) and was rolled back` plus the same
   unchanged suffix, again leaving the working tree untouched. If a
   rollback restore itself fails, the refresh instead reports
   `publication failed (<cause>) and rollback left inconsistent state
   (<destination>: <restore error>, ...)` with no unchanged suffix:
   records restored before the failed restore stay rolled back, records
   never published stay untouched, and the record whose restore failed
   (named in the message, e.g. `vendor-manifest.json`) stays published.
   Staging is discarded in every failure path, so re-running the refresh
   starts from the checked-in tree plus whatever incomplete-rollback
   change remains. After any publication failure, verify with
   `git status --short` and `git diff -- <record paths>` which records
   changed, run `./scripts/dashboard/check-dashboard-vendor.py` to confirm the
   mismatch, then either `git checkout -- <changed records>` back to a
   consistent state or fix the cause and re-run the refresh.
3. Confirm `./scripts/dashboard/check-dashboard-vendor.py` exits 0.
4. Load the dashboard (`orbit web serve`) and check Markdown rendering.

`make ci-fast` runs the same digest, `package.json`, and lockfile check. A
swapped blob, a missing or drifted `package-lock.json`, or a Dependabot
version bump that does not refresh the copies fails CI.

### Marked list patches

The refresh script applies `marked-list-setext-tabs` to the pinned Marked 18.3.0
bundle before computing its digest. The list continuation guard recognizes
the same trailing spaces and tabs as the Setext heading rule, so an
outdented underline stays literal and an indented underline forms a heading.
The same patch also lets a zero-padded ordered marker whose numeric start
is 1 (such as `01.` or `001)`) interrupt a paragraph, as CommonMark allows
leading zeroes in its 1–9 digit marker, while a marker starting at 2 still
stays continuation text. This applies to both the dashboard and the embedded
MCP task panel.
When upgrading Marked, check both forms with real tabs and check the
zero-padded forms, and remove the manifest patch entry and its refresh code
once the upstream release handles all of them.

## Advisories and new releases

`.github/dependabot.yml` includes an `npm` ecosystem on the dashboard
directory (where `package.json` lives),
targeting `agent-main`, on a weekly schedule. That is the release-watch:
Dependabot opens version PRs when npm publishes a new `dompurify` or
`marked`.

GitHub security alerts fire against `package-lock.json` for these two
packages. The workspace `dependabot-alert-sweep` job collects those alerts
and files remediation tasks. `cargo-deny` does not cover these files.
