#!/usr/bin/env bash
# Extract the tagged CHANGELOG section used as GitHub Release notes.
#
# Usage: changelog-release-notes.sh <version> [changelog_path] [output_path]
#        changelog-release-notes.sh <version> --commit <commit>
#
# Prints the `## <version>` section body (up to the next `## ` heading),
# rendering task markers as public pull request searches, to
# stdout, or to output_path when given. publish-release and release-check
# share this routine so a tag can never reach GitHub with notes that the
# pre-tag check would have refused.
#
# GitHub refuses release bodies of 125,000 characters or more, so a missing
# or empty section, or one of 125,000 characters or more, exits 1 naming the
# cause. Usage errors exit 2.
set -euo pipefail

# GitHub's release-body limit. Sections at or above it fail the release, so
# the pre-tag check refuses them before a tag exists.
NOTES_LIMIT=125000

if [[ $# -lt 1 || -z "${1:-}" ]]; then
  echo "changelog-release-notes: usage: changelog-release-notes.sh <version> [changelog_path] [output_path]" >&2
  exit 2
fi
version="$1"
changelog="${2:-CHANGELOG.md}"
output="${3:-}"
commit_tmp=""
if [[ "$changelog" == "--commit" ]]; then
  if [[ $# -ne 3 || -z "${3:-}" ]]; then
    echo "changelog-release-notes: --commit requires a commit" >&2
    exit 2
  fi
  commit_tmp="$(mktemp)"
  trap 'rm -f "$commit_tmp"' EXIT
  git show "$3:CHANGELOG.md" > "$commit_tmp"
  changelog="$commit_tmp"
  output=""
fi

if [[ ! -f "$changelog" ]]; then
  echo "changelog-release-notes: changelog not found: $changelog (no section for $version)" >&2
  exit 1
fi

notes_tmp="$(mktemp)"
trap 'rm -f "$notes_tmp" ${commit_tmp:+"$commit_tmp"}' EXIT

awk -v version="$version" '
  /^## / { if (found) exit; if ($2 == version) { found = 1; next } }
  found
' "$changelog" | sed -E 's|\[([A-Z][A-Z0-9]{1,15}-[0-9]{1,8})\]|[Pull request](https://github.com/constellation-works/orbit/pulls?q=is%3Apr%20is%3Amerged%20%22\1%22)|g' > "$notes_tmp"

if ! grep -q '[^[:space:]]' "$notes_tmp"; then
  echo "CHANGELOG.md has no non-empty section for $version" >&2
  exit 1
fi

if [ "$(wc -m < "$notes_tmp")" -ge "$NOTES_LIMIT" ]; then
  echo "CHANGELOG section for $version reaches or exceeds GitHub's 125000-character release body limit" >&2
  exit 1
fi

if [[ -n "$output" ]]; then
  cat "$notes_tmp" > "$output"
else
  cat "$notes_tmp"
fi
