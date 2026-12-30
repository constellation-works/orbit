#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: scripts/docs/generate-doc-indexes.sh [--check] [repo-root]" >&2
}

check_only=0
if [[ "${1:-}" == "--check" ]]; then
  check_only=1
  shift
fi

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
  usage
  exit 0
fi

if [[ "$#" -gt 1 ]]; then
  usage
  exit 2
fi

repo_root="${1:-${ORBIT_REPO_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}}"
docs_dir="$repo_root/docs"
runbooks_dir="$docs_dir/runbooks"
design_dir="$docs_dir/design"
qa_dir="$docs_dir/agents/records/qa"
rca_dir="$docs_dir/agents/records/rca"
archived_dir="$design_dir/_archived"

if [[ ! -d "$runbooks_dir" || ! -d "$design_dir" || ! -d "$rca_dir" ]]; then
  echo "error: expected docs/runbooks, docs/design, and docs/agents/records/rca under $repo_root" >&2
  exit 1
fi

export LC_ALL=C

frontmatter_value() {
  local file="$1"
  local key="$2"

  awk -v wanted="$key" '
    NR == 1 && $0 == "---" { in_frontmatter = 1; next }
    in_frontmatter && $0 == "---" { exit }
    in_frontmatter && index($0, wanted ":") == 1 {
      value = substr($0, length(wanted) + 2)
      sub(/^[[:space:]]+/, "", value)
      if (length(value) >= 2) {
        first = substr(value, 1, 1)
        last = substr(value, length(value), 1)
        if ((first == "\"" && last == "\"") || (first == "\047" && last == "\047")) {
          value = substr(value, 2, length(value) - 2)
        }
      }
      print value
      exit
    }
  ' "$file"
}

first_h1() {
  awk '/^# / { sub(/^# /, ""); print; exit }' "$1"
}

first_body_paragraph() {
  awk '
    NR == 1 && $0 == "---" { in_frontmatter = 1; next }
    in_frontmatter && $0 == "---" { in_frontmatter = 0; next }
    in_frontmatter { next }
    /^#/ { if (started) exit; next }
    /^>/ { if (started) exit; next }
    /^[[:space:]]*$/ { if (started) exit; next }
    {
      if (started) paragraph = paragraph " " $0
      else paragraph = $0
      started = 1
    }
    END {
      if (match(paragraph, /[.!?][[:space:]]/)) {
        paragraph = substr(paragraph, 1, RSTART)
      }
      print paragraph
    }
  ' "$1"
}

titleize_slug() {
  printf '%s\n' "$1" | awk '
    {
      gsub(/-/, " ")
      for (i = 1; i <= NF; i++) {
        $i = toupper(substr($i, 1, 1)) substr($i, 2)
        if ($i == "Mcp") $i = "MCP"
        if ($i == "Cli") $i = "CLI"
        if ($i == "Adr") $i = "ADR"
      }
      print
    }
  '
}

clean_design_title() {
  local title="$1"
  title="${title% — Overview}"
  title="${title% - Overview}"
  title="${title% — Decisions}"
  title="${title% - Decisions}"
  printf '%s\n' "$title"
}

markdown_escape() {
  local value="$1"
  value="$(printf '%s\n' "$value" | sed -E 's/\[([^][]+)\]\([^)]+\)/\1/g')"
  value="${value//|/\\|}"
  printf '%s' "$value"
}

# Escape a Git path so it is one record in the newline-delimited snapshot.
# Double a backslash first, then encode a real newline as backslash + n, so
# the two stay distinct and a newline inside a path cannot split the record.
escape_visible_path() {
  local value="$1"

  value="${value//\\/\\\\}"
  value="${value//$'\n'/$'\\n'}"
  printf '%s' "$value"
}

# Both helpers test the snapshot read in the main flow below, so no Git call runs inside
# a conditional where a failed query would look like "not visible". The queried path is
# escaped the same way as the snapshot, so the match is one whole Git path.
is_versioned() {
  local file="$1"
  local relative="${file#"$repo_root/"}"

  relative="$(escape_visible_path "$relative")"
  [[ "$git_visible_lines" == *$'\n'"$relative"$'\n'* ]]
}

# A directory counts as a feature candidate only when Git sees at least one
# file inside it (tracked, or untracked but not ignored). Local-only
# directories such as Git-ignored notes never reach the strict entry-doc rule.
# The prefix is matched at the start of a record, not inside another path.
dir_is_versioned() {
  local directory="$1"
  local relative="${directory#"$repo_root/"}"

  relative="$(escape_visible_path "$relative")"
  [[ "$git_visible_lines" == *$'\n'"$relative/"* ]]
}

# An active feature's entry doc is its 1_overview.md (STD-06 §R2); there is no fallback.
design_entry_doc() {
  local directory="$1"

  if [[ ! -f "$directory/1_overview.md" ]]; then
    echo "error: $directory has no 1_overview.md entry document" >&2
    return 1
  fi
  printf '%s\n' "$directory/1_overview.md"
}

# Archived folders keep whatever entry doc they were archived with, including a 1_scope.md.
archived_entry_doc() {
  local directory="$1"
  local candidate

  for candidate in 1_overview.md 1_scope.md; do
    if [[ -f "$directory/$candidate" ]]; then
      printf '%s\n' "$directory/$candidate"
      return
    fi
  done

  candidate="$(find "$directory" -maxdepth 1 -type f -name '*.md' | sort | sed -n '1p')"
  if [[ -z "$candidate" ]]; then
    echo "error: no top-level Markdown entry document in $directory" >&2
    return 1
  fi
  printf '%s\n' "$candidate"
}

render_guide_row() {
  local file="$1"
  local title
  local summary
  local relative

  if ! is_versioned "$file"; then
    return
  fi

  title="$(first_h1 "$file")"
  title="${title:-$(basename "$file" .md)}"
  summary="$(frontmatter_value "$file" summary)"
  if [[ -z "$summary" ]]; then
    summary="$(first_body_paragraph "$file")"
  fi

  relative="${file#"$docs_dir/"}"
  printf '| [%s](./%s) | %s |\n' \
    "$(markdown_escape "$title")" \
    "$relative" \
    "$(markdown_escape "$summary")"
}

render_guide_rows() {
  local directory="$1"
  local excluded="${2:-}"
  local file

  while IFS= read -r file; do
    render_guide_row "$file"
  done < <(find "$directory" -maxdepth 1 -type f -name '*.md' ! -path "$docs_dir/INDEX.md" ! -name "${excluded:-.}" | sort)
}

# The root of docs/ holds the index, the start page, the config guide and the development map; every other page
# belongs in a folder that answers one question. See docs/design/doc-layout/2_design.md.
check_docs_root() {
  local file
  local name
  local allowed
  local ok
  local failed=0

  while IFS= read -r file; do
    name="$(basename "$file")"
    ok=0
    for allowed in INDEX.md README.md CONFIG.md DEVELOPMENT.md; do
      if [[ "$name" == "$allowed" ]]; then
        ok=1
      fi
    done
    if [[ "$ok" -eq 0 ]]; then
      echo "error: docs/$name sits at the docs root; the root holds only INDEX.md, README.md, CONFIG.md and DEVELOPMENT.md, so move it into a folder" >&2
      failed=1
    fi
  done < <(find "$docs_dir" -maxdepth 1 -type f -name '*.md' | sort)

  return "$failed"
}

# Check every runbook file, including untracked files; the folder's README.md, the
# authoring guide, templates and metadata are exempt.
check_runbook_names() {
  local file name stem id
  while IFS= read -r -d '' file; do
    name="${file##*/}"
    case "$name" in CONVENTIONS.md | README.md | *.json | _template*) continue ;; esac
    if [[ ! "$name" =~ ^RB-[0-9]{2}-[a-z0-9-]+\.md$ ]]; then
      echo "error: invalid runbook filename: $file" >&2
      return 1
    fi
    stem="${name%.md}"
    id="$(frontmatter_value "$file" id)"
    if [[ "$id" != "$stem" ]]; then
      echo "error: runbook id in $file must equal $stem" >&2
      return 1
    fi
  done < <(find "$runbooks_dir" -maxdepth 1 -type f -print0)
}

# Audience mapping and the default for new runbooks are documented in
# docs/runbooks/CONVENTIONS.md; no per-runbook frontmatter field is needed.
runbook_group() {
  case "$(basename "$1")" in
    CONVENTIONS.md | RB-02-build-budget.md | RB-04-codeql-local.md | RB-05-compiler-cache.md | RB-13-perf-timing-protocol.md | RB-14-qa-full-sweep.md | RB-15-release.md | RB-21-web-memory-soak.md | RB-22-website-validation.md | RB-52-desktop-release.md)
      printf '%s\n' 'Develop and release'
      ;;
    *)
      printf '%s\n' 'Operate Orbit'
      ;;
  esac
}

render_runbook_rows() {
  local group="$1"
  local file
  local doc_type
  local summary
  local title
  local relative

  while IFS= read -r file; do
    if [[ "${file##*/}" == _template* || "${file##*/}" == README.md ]] || ! is_versioned "$file"; then
      continue
    fi

    if [[ "$(runbook_group "$file")" != "$group" ]]; then
      continue
    fi

    doc_type="$(frontmatter_value "$file" type)"
    summary="$(frontmatter_value "$file" summary)"
    title="$(first_h1 "$file")"

    if [[ "$doc_type" != "runbook" || -z "$summary" || -z "$title" ]]; then
      echo "error: $file needs type: runbook, a summary, and an H1" >&2
      return 1
    fi

    relative="${file#"$docs_dir/"}"
    printf '| [%s](./%s) | %s |\n' \
      "$(markdown_escape "$title")" \
      "$relative" \
      "$(markdown_escape "$summary")"
  done < <(find "$runbooks_dir" -maxdepth 1 -type f -name '*.md' | sort)
}

render_rca_rows() {
  local file
  local doc_type
  local summary
  local incident_date
  local title
  local relative

  while IFS= read -r file; do
    if ! is_versioned "$file"; then
      continue
    fi

    doc_type="$(frontmatter_value "$file" type)"
    summary="$(frontmatter_value "$file" summary)"
    incident_date="$(frontmatter_value "$file" incident_date)"
    title="$(first_h1 "$file")"

    if [[ "$doc_type" != "context" || -z "$summary" || -z "$incident_date" || -z "$title" ]]; then
      echo "error: $file needs type: context, a summary, an incident_date, and an H1" >&2
      return 1
    fi

    relative="${file#"$docs_dir/"}"
    printf '| [%s](./%s) | %s | %s |\n' \
      "$(markdown_escape "$title")" \
      "$relative" \
      "$(markdown_escape "$incident_date")" \
      "$(markdown_escape "$summary")"
  done < <(find "$rca_dir" -maxdepth 1 -type f -name '*.md' | sort -r)
}

design_feature_title() {
  local directory="$1"
  local entry="$2"
  local title

  # An archived scope doc's H1 is a sentence ("Scope: …"); the Feature column wants the folder's name.
  if [[ "$(basename "$entry")" == "1_scope.md" ]]; then
    title="$(titleize_slug "$(basename "$directory")")"
  else
    title="$(frontmatter_value "$entry" title)"
  fi

  if [[ -z "$title" ]]; then
    if [[ "$(basename "$entry")" == "1_overview.md" ]]; then
      title="$(first_h1 "$entry")"
    else
      title="$(titleize_slug "$(basename "$directory")")"
    fi
  fi
  clean_design_title "$title"
}

# Delivery stages, in board order. `stage` says how far the feature is built; `status` only
# says whether its design doc is approved. Both are documented in docs/design/CONVENTIONS.md.
feature_stages=(building designing idea shipped parked)

render_feature_board() {
  local directory
  local entry
  local stage
  local known
  local wanted
  local count
  local rows
  local next
  local owner
  local relative
  local -a entries=()

  while IFS= read -r directory; do
    if ! dir_is_versioned "$directory"; then
      continue
    fi
    entry="$(design_entry_doc "$directory")" || return 1
    if ! is_versioned "$entry"; then
      continue
    fi
    stage="$(frontmatter_value "$entry" stage)"
    known=0
    for wanted in "${feature_stages[@]}"; do
      if [[ "$stage" == "$wanted" ]]; then
        known=1
      fi
    done
    if [[ "$known" -eq 0 ]]; then
      echo "error: $entry needs stage: one of ${feature_stages[*]} (got '${stage}')" >&2
      return 1
    fi
    entries+=("$directory")
  done < <(find "$design_dir" -mindepth 1 -maxdepth 1 -type d ! -name '_templates' ! -name '_archived' | sort)

  for wanted in "${feature_stages[@]}"; do
    count=0
    rows=""
    for directory in "${entries[@]}"; do
      entry="$(design_entry_doc "$directory")"
      if [[ "$(frontmatter_value "$entry" stage)" != "$wanted" ]]; then
        continue
      fi
      count=$((count + 1))
      next="$(frontmatter_value "$entry" next)"
      owner="$(frontmatter_value "$entry" owner)"
      relative="${entry#"$design_dir/"}"
      rows+="$(printf '| [%s](./%s) | %s | %s |' \
        "$(markdown_escape "$(design_feature_title "$directory" "$entry")")" \
        "$relative" \
        "$(markdown_escape "${next:-—}")" \
        "$(markdown_escape "${owner:-—}")")"$'\n'
    done
    if [[ "$count" -eq 0 ]]; then
      continue
    fi
    printf '\n### %s (%d)\n\n' "$(titleize_slug "$wanted")" "$count"
    printf '| Feature | Next | Lead |\n'
    printf '| --- | --- | --- |\n'
    printf '%s' "$rows"
  done
}

# The folder of the design of the project as a whole, the only one that takes DS-00.
project_design="0-orbit"

# Every design's entry doc carries a permanent `DS-nn` id (STD-06 §R18). Active and archived
# designs are read together, so a number is never held twice, and listed in id order.
render_design_ids() {
  local directory
  local entry
  local name
  local id
  local number
  local first
  local stage
  local relative
  local seen=$'\n'
  local rows=""

  while IFS= read -r directory; do
    if ! dir_is_versioned "$directory"; then
      continue
    fi
    if [[ "$directory" == "$archived_dir/"* ]]; then
      entry="$(archived_entry_doc "$directory")" || return 1
      stage="archived"
    else
      entry="$(design_entry_doc "$directory")" || return 1
      stage="$(frontmatter_value "$entry" stage)"
    fi
    if ! is_versioned "$entry"; then
      continue
    fi

    id="$(frontmatter_value "$entry" id)"
    if [[ -z "$id" ]]; then
      echo "error: $entry needs id: DS-nn, the design's permanent number" >&2
      return 1
    fi
    if [[ ! "$id" =~ ^DS-([0-9]{2}|[1-9][0-9]{2,})$ ]]; then
      echo "error: $entry has a malformed id '$id'; expected DS-nn" >&2
      return 1
    fi

    name="${directory##*/}"
    if [[ "$directory" == "$design_dir/$project_design" ]]; then
      if [[ "$id" != "DS-00" ]]; then
        echo "error: $entry is the project design and must carry id: DS-00 (got '$id')" >&2
        return 1
      fi
      if [[ ! -f "$directory/3_vision.md" ]] || ! is_versioned "$directory/3_vision.md"; then
        echo "error: $directory has no 3_vision.md, which the project design needs" >&2
        return 1
      fi
    elif [[ "$name" == 0-* || "$id" == "DS-00" ]]; then
      echo "error: $directory is not named $project_design; only docs/design/$project_design takes the 0- prefix and id DS-00" >&2
      return 1
    fi

    relative="${entry#"$design_dir/"}"
    if [[ "$seen" == *$'\n'"$id "* ]]; then
      first="${seen#*$'\n'"$id "}"
      echo "error: duplicate design id $id in ${first%%$'\n'*} and $relative" >&2
      return 1
    fi
    seen+="$id $relative"$'\n'

    number="${id#DS-}"
    rows+="$(printf '%s\t| %s | [%s](./%s) | %s |' \
      "$number" \
      "$id" \
      "$(markdown_escape "$(design_feature_title "$directory" "$entry")")" \
      "$relative" \
      "$(titleize_slug "$stage")")"$'\n'
  done < <(
    find "$design_dir" -mindepth 1 -maxdepth 1 -type d ! -name '_templates' ! -name '_archived' | sort
    if [[ -d "$archived_dir" ]]; then
      find "$archived_dir" -mindepth 1 -maxdepth 1 -type d | sort
    fi
  )

  printf '\n### By id\n\n'
  printf '| Id | Feature | Stage |\n'
  printf '| --- | --- | --- |\n'
  printf '%s' "$rows" | sort -n | cut -f2-
}

render_index() {
  local output="$1"
  local last_validated

  last_validated="$(frontmatter_value "$docs_dir/INDEX.md" last_validated)"

  {
    printf '%s\n' '---'
    printf '%s\n' 'type: context'
    printf '%s\n' 'summary: Entry point for Orbit guides, reference, design patterns, QA records, runbooks, feature designs, and incident root cause analyses.'
    printf '%s\n' 'created_date: 2026-07-16'
    if [[ -n "$last_validated" ]]; then
      printf 'last_validated: %s\n' "$last_validated"
    fi
    printf '%s\n' 'tags: [docs, index, design, operations, runbooks, incidents]'
    printf '%s\n' 'related_features: [activity-job, auditability, routines]'
    printf '%s\n' 'related_artifacts: [ORB-10014, ORB-11416]'
    printf '%s\n' '---'
    printf '\n# Orbit Documentation Index\n\n'
    printf '%s\n' '<!-- Generated by scripts/docs/generate-doc-indexes.sh; do not edit directly. -->'
    printf '\nUse this index to find guides and reference, reusable design patterns, QA evidence,\n'
    printf 'operational and contributor procedures, feature designs, and incident reviews.\n\n'
    printf '## Guides and reference\n\n'
    printf '### Guides\n\n'
    printf '| Guide | Purpose |\n'
    printf '| --- | --- |\n'
    render_guide_row "$docs_dir/config/README.md"
    render_guide_rows "$docs_dir" CONFIG.md
    printf '\n### Principles\n\n'
    printf 'Stances Orbit holds across features, with the reason and the cost, one page each under\n'
    printf '`docs/principles/`. Admission and page shape: [principle conventions](./principles/CONVENTIONS.md).\n\n'
    printf '| Principle | Summary |\n'
    printf '| --- | --- |\n'
    render_guide_rows "$docs_dir/principles" CONVENTIONS.md
    printf '\n### Lessons\n\n'
    printf 'Lessons learned while building Orbit, one file each under `docs/design/0-orbit/references/lessons/`,\n'
    printf 'with the project design. They may not apply to everyone or in every case, but they shaped some of\n'
    printf 'the decisions we made.\n\n'
    printf '| Lesson | Summary |\n'
    printf '| --- | --- |\n'
    render_guide_rows "$docs_dir/design/0-orbit/references/lessons"
    printf '\n### Architecture\n\n'
    printf 'Code map of the current tree: end-to-end data flow, store and federation, surfaces, and one page per crate. Design intent stays in `docs/design/`.\n\n'
    printf '| Page | Purpose |\n'
    printf '| --- | --- |\n'
    render_guide_rows "$docs_dir/architecture"
    printf '\n### Design patterns\n\n'
    printf '| Pattern | Purpose |\n'
    printf '| --- | --- |\n'
    render_guide_rows "$docs_dir/design-patterns"
    printf '\n### QA records\n\n'
    printf 'These records describe evidence at the recorded commit or date; they do not certify the current tree.\n\n'
    printf '| Record | Purpose |\n'
    printf '| --- | --- |\n'
    render_guide_rows "$qa_dir"
    printf '\n'
    printf '## Runbooks\n\n'
    printf 'Each runbook is scoped to one goal or tightly coupled failure mode.\n'
    printf 'Update the source runbook when\n'
    printf 'CLI behavior, state layout, or recovery semantics change.\n\n'
    printf '### Operate Orbit\n\n'
    printf '| Runbook | Purpose |\n'
    printf '| --- | --- |\n'
    render_runbook_rows 'Operate Orbit'
    printf '\n### Develop and release\n\n'
    printf '| Runbook | Purpose |\n'
    printf '| --- | --- |\n'
    render_runbook_rows 'Develop and release'
    printf '\nAuthoring rules live in [runbook conventions](./runbooks/CONVENTIONS.md).\n\n'
    printf 'These docs are host-agnostic. Host inventories, credentials, ports, enabled units,\n'
    printf 'and machine-specific sync topology belong in the operator\047s private knowledge base.\n\n'
    printf '## Root Cause Analyses\n\n'
    printf 'Incident reviews preserve impact, timelines, causal evidence, uncertainty, and follow-up tracking.\n\n'
    printf '| Incident | Date | Summary |\n'
    printf '| --- | --- | --- |\n'
    render_rca_rows
    printf '\n'
    printf '## Designs\n\n'
    printf 'Browse the [feature board](./design/FEATURES.md) and [design conventions](./design/CONVENTIONS.md).\n\n'
    printf 'Regenerate this file with `scripts/docs/generate-doc-indexes.sh`.\n'
  } > "$output"
}

render_features() {
  local output="$1"
  local directory entry relative

  {
    printf -- '---\ntype: context\nsummary: "Where each feature design in docs/design/ stands, generated from its entry doc."\ncreated_date: 2026-11-27\n---\n\n'
    printf '# Feature board\n\n'
    printf '%s\n' '<!-- Generated by scripts/docs/generate-doc-indexes.sh; do not edit directly. -->'
    printf '\nWhere each feature in `docs/design/` stands, from the `stage` and `next` fields of its\n'
    printf 'entry doc. Stages run idea, designing, building, shipped, with parked for work on hold.\n'
    printf 'Live task progress is in Orbit; this board records what the feature lead last set.\n'
    printf 'The last table lists every design by its permanent id.\n'
    render_feature_board
    if [[ -d "$archived_dir" ]]; then
      printf '\n### Archived\n\n'
      printf '| Feature |\n| --- |\n'
      while IFS= read -r directory; do
        entry="$(archived_entry_doc "$directory")" || return 1
        if ! is_versioned "$entry"; then
          continue
        fi
        relative="${entry#"$design_dir/"}"
        printf '| [%s](./%s) |\n' "$(markdown_escape "$(design_feature_title "$directory" "$entry")")" "$relative"
      done < <(find "$archived_dir" -mindepth 1 -maxdepth 1 -type d | sort)
    fi
    render_design_ids
  } > "$output"
}

# Coverage and frontmatter audit (--check only; STD-09 §R15, §R16, §R33). Every
# Git-visible Markdown file under docs/ must be reachable through the rendered
# indexes' link structure (INDEX to the start page and folder lists to guides;
# FEATURES to entry docs) and, unless exempt below, carry type and summary
# frontmatter. Rendering alone only reads folders this script knows, so this audit
# is what reports a file in a folder no index reads. Exceptions, one reason each:
# - docs/standards/: vendored canon, read-only; its own schema has no `type`.
# - docs/design/<feature>/ beyond the entry doc, and the same under _archived/:
#   behind the feature's FEATURES.md entry doc (§R16 exception).
# - docs/design/_templates/: scaffolds for new designs, not documents.
# - docs/design/_archived/README.md: the archived folder's own list.
# - docs/agents/corpus/: generated corpus; agent-corpus.py owns its schema and index.
# - docs/INDEX.md: this generated index itself; its frontmatter is by construction.
# - docs/config/AGENTS.md, docs/config/CLAUDE.md: agent instruction files (§R15
#   exempts them; STD-11 governs them).
# Also exempt from both audits: docs/runbooks/README.md (the runbooks folder
# list) and docs/runbooks/_template* (templates), mirroring the render exemptions
# above. Frontmatter-only: docs/design/FEATURES.md (generated here).
check_docs_coverage() {
  python3 - "$repo_root" "$tmp_dir/INDEX.md" "$tmp_dir/FEATURES.md" <<'PY'
import html
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit

try:
    import yaml
except ImportError:
    print("error: --check needs PyYAML (import yaml) to read frontmatter; install it "
          "for this python3", file=sys.stderr)
    sys.exit(1)

root = Path(sys.argv[1])
rendered_index, rendered_features = sys.argv[2], sys.argv[3]

try:
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
         "--", "docs"],
        cwd=root, check=True, capture_output=True,
    ).stdout
except subprocess.CalledProcessError:
    print("error: git ls-files failed under %s, so --check cannot audit docs/"
          % root, file=sys.stderr)
    sys.exit(1)

candidates = sorted(
    name for name in (part.decode("utf-8", "surrogateescape")
                      for part in listed.split(b"\0") if part)
    if name.endswith(".md") and (root / name).is_file()
)
candidate_set = set(candidates)

INLINE_LINK = re.compile(
    r"(?P<bang>!)?\[(?:[^\[\]\\]|\\.|\[[^\[\]]*\])*\]"
    r"\(\s*(?:<(?P<angle>[^>\n]+)>|"
    r"(?P<plain>(?:[^\s()\\]|\\.|\([^()]*\))+))"
    r"(?:\s+(?:\"[^\"]*\"|'[^']*'|\([^()]*\)))?\s*\)"
)
REFERENCE_DEF = re.compile(
    r"^ {0,3}\[(?P<label>(?:[^\[\]\\]|\\.)+)\]:"
    r"[ \t]*(?:\n[ \t]*)?(?:<(?P<angle>[^>\n]+)>|(?P<plain>\S+))"
    r"(?:[ \t]+(?:\n[ \t]*)?(?:\"[^\"]*\"|'[^']*'|\([^()]*\)))?[ \t]*$",
    re.MULTILINE,
)
REFERENCE_USE = re.compile(
    r"(?P<bang>!)?\[(?P<text>(?:[^\[\]\\]|\\.)+)\]"
    r"(?:\[(?P<label>(?:[^\[\]\\]|\\.)*)\])?"
)
BLOCK_QUOTE = re.compile(r"^ {0,3}> ?")
LIST_ITEM = re.compile(
    r"^(?P<lead> {0,3})(?P<marker>[-+*]|(?P<number>\d{1,9})[.)])(?P<gap> +|$)"
)
FENCE = re.compile(r"^ {0,3}(?P<ticks>`{3,}(?=[^`]*$)|~{3,})")
HEADING = re.compile(r"^ {0,3}#{1,6}(?: |$)")
THEMATIC_BREAK = re.compile(r"^ {0,3}([-*_])(?: *\1){2,} *$")
SETEXT_UNDERLINE = re.compile(r"^ {0,3}(?:=+|-+) *$")
TABLE_DELIMITER = re.compile(r"^ {0,3}\|? *:?-+:? *(?:\| *:?-+:? *)*\|? *$")
COMMENT_BLOCK = re.compile(r"^ {0,3}<!--")
INLINE_OPENER = re.compile(r"\\.|`+|<!--", re.DOTALL)


def blank(match):
    return re.sub(r"[^\n]", " ", match.group())


def mask_inline(text):
    """Blank the code spans and HTML comments of one block, whichever opens first."""
    out = []
    done = 0
    pos = 0
    while True:
        opener = INLINE_OPENER.search(text, pos)
        if not opener:
            break
        token = opener.group()
        pos = opener.end()
        if token[0] == "\\":
            continue
        if token[0] == "`":
            closer = re.compile("(?<!`)%s(?!`)" % token).search(text, pos)
        else:
            closer = re.compile("-->").search(text, opener.start() + 2)
        if closer:
            out.append(text[done:opener.start()])
            out.append(re.sub(r"[^\n]", " ", text[opener.start():closer.end()]))
            done = pos = closer.end()
    out.append(text[done:])
    return "".join(out)


def starts_block(line):
    """Whether `line` ends an open paragraph instead of lazily continuing it."""
    return bool(FENCE.match(line) or HEADING.match(line)
                or THEMATIC_BREAK.match(line) or COMMENT_BLOCK.match(line))


def markdown_blocks(text):
    """Read the block structure that decides where a link can render.

    Returns the reference definitions and the separate runs of inline text
    (paragraphs, headings and table cells), leaving out code blocks and comment
    blocks, including those nested in block quotes and list items.
    """
    definitions = {}
    segments = []
    paragraph = []
    containers = []  # 0 for a block quote, else a list item's content column
    raw_end = None  # closes the open fenced or HTML comment block
    in_table = False

    def close():
        nonlocal in_table
        in_table = False
        content = "\n".join(paragraph)
        paragraph.clear()
        # Only the start of a paragraph can define references.
        while True:
            match = REFERENCE_DEF.match(content)
            if not match:
                break
            key = normalize_label(match["label"])
            if key:
                definitions.setdefault(key, match["angle"] or match["plain"])
            content = content[match.end():].lstrip("\n")
        segments.append(content)

    def add_row(row):
        segments.extend(re.split(r"(?<!\\)\|", row))

    for line in text.split("\n"):
        line = line.expandtabs(4)
        matched = 0
        for width in containers:
            if width == 0:
                quote = BLOCK_QUOTE.match(line)
                if not quote:
                    break
                line = line[quote.end():]
            elif line.startswith(" " * width):
                line = line[width:]
            elif line.strip():
                break
            matched += 1
        if raw_end:
            if matched == len(containers):
                if raw_end.search(line):
                    raw_end = None
                continue
            raw_end = None  # the enclosing quote or list item ended
        opened = []
        while not THEMATIC_BREAK.match(line):
            quote = BLOCK_QUOTE.match(line)
            if quote:
                opened.append(0)
                line = line[quote.end():]
                continue
            item = LIST_ITEM.match(line)
            if not item:
                break
            rest = line[item.end():]
            # An empty item, or a list not starting at 1, cannot interrupt a paragraph.
            if (paragraph and not opened and matched == len(containers)
                    and (not rest or item["number"] not in (None, "1"))):
                break
            gap = len(item["gap"]) if rest and len(item["gap"]) <= 4 else 1
            opened.append(len(item["lead"]) + len(item["marker"]) + gap)
            line = line[item.end("marker") + gap:]
        if opened:
            close()
            containers[matched:] = opened
        elif matched < len(containers):
            if paragraph and line.strip() and not starts_block(line):
                paragraph.append(line.lstrip())
                continue
            close()
            del containers[matched:]
        fence = FENCE.match(line)
        if not line.strip():
            close()
        elif fence:
            close()
            ticks = fence["ticks"]
            raw_end = re.compile(r"^ {0,3}%s{%d,} *$" % (ticks[0], len(ticks)))
        elif COMMENT_BLOCK.match(line):
            close()
            if "-->" not in line:
                raw_end = re.compile("-->")
        elif line.startswith("    ") and not paragraph:
            continue
        elif HEADING.match(line):
            close()
            segments.append(line)
        elif (paragraph and "|" in paragraph[-1] and "|" in line
              and TABLE_DELIMITER.match(line)):
            header = paragraph.pop()
            close()
            add_row(header)
            in_table = True
        elif THEMATIC_BREAK.match(line) or (paragraph and SETEXT_UNDERLINE.match(line)):
            close()
        elif in_table:
            add_row(line)
        else:
            paragraph.append(line.lstrip())
    close()
    return definitions, segments


def normalize_label(label):
    return " ".join(label.strip().split()).casefold()


def normalize_target(raw_destination, base):
    destination = html.unescape(re.sub(r"\\(.)", r"\1", raw_destination))
    target = destination.split("#", 1)[0].strip()
    if not target:
        return None
    url = urlsplit(target)
    if url.scheme or url.netloc or target.startswith("/"):
        return None
    return os.path.normpath(os.path.join(base, target))


def link_targets(text, base):
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    text = re.sub(
        r"\A---[ \t]*\n(?:.*?\n)?(?:---|\.\.\.)[ \t]*(?:\n|$)",
        "", text, count=1, flags=re.DOTALL,
    )
    definitions, segments = markdown_blocks(text)
    destinations = []
    for segment in segments:
        links = re.sub(r"\\\\|\\!|\\\[", blank, mask_inline(segment))
        for match in INLINE_LINK.finditer(links):
            if not match["bang"]:
                destinations.append(match["angle"] or match["plain"])
        for match in REFERENCE_USE.finditer(INLINE_LINK.sub(blank, links)):
            if match["bang"]:
                continue
            # Masking keeps offsets, so a label holding code reads from the source.
            group = "label" if match["label"] else "text"
            key = normalize_label(segment[match.start(group):match.end(group)])
            if key in definitions:
                destinations.append(definitions[key])
    targets = []
    for raw in destinations:
        normalized = normalize_target(raw, base)
        if normalized is not None:
            targets.append(normalized)
    return targets


def feature_entry(folder, archived):
    """The entry doc FEATURES.md links for a design folder, as the renderer picks it."""
    if not archived:
        return "1_overview.md"
    for name in ("1_overview.md", "1_scope.md"):
        if (root / folder / name).is_file():
            return name
    return min((page.name for page in (root / folder).glob("*.md") if page.is_file()),
               default=None)


def feature_non_entry(path):
    parts = path.split("/")
    if parts[:2] != ["docs", "design"] or len(parts) < 4 or parts[2] == "_templates":
        return False
    archived = parts[2] == "_archived"
    depth = 4 if archived else 3
    if len(parts) <= depth:
        return False
    folder = "/".join(parts[:depth])
    return "/".join(parts[depth:]) != feature_entry(folder, archived)


COVERAGE_PREFIXES = ("docs/standards/", "docs/agents/corpus/",
                     "docs/design/_templates/")
COVERAGE_EXACT = {"docs/INDEX.md", "docs/design/_archived/README.md",
                  "docs/config/AGENTS.md", "docs/config/CLAUDE.md",
                  "docs/runbooks/README.md"}


def coverage_exempt(path):
    return (path.startswith(COVERAGE_PREFIXES) or path in COVERAGE_EXACT
            or path.startswith("docs/runbooks/_template")
            or feature_non_entry(path))


def frontmatter_exempt(path):
    if coverage_exempt(path) or path == "docs/design/FEATURES.md":
        return True
    if path == "docs/runbooks/README.md" or path.startswith("docs/runbooks/_template"):
        return True
    return False


def frontmatter_missing(path):
    lines = (root / path).read_text(encoding="utf-8", errors="replace").splitlines()
    if not lines or lines[0].rstrip(" \t") != "---":
        return ["type", "summary"], "missing YAML frontmatter"
    end = None
    for idx in range(1, len(lines)):
        if lines[idx].rstrip(" \t") == "---":
            end = idx
            break
    if end is None:
        return ["type", "summary"], "missing closing frontmatter fence"
    # Composed nodes carry YAML's resolved tags without constructing any value.
    try:
        document = yaml.compose("\n".join(lines[1:end]) + "\n", Loader=yaml.SafeLoader)
    except yaml.YAMLError as error:
        return ["type", "summary"], "invalid YAML frontmatter: %s" % " ".join(str(error).split())
    found = {}
    if isinstance(document, yaml.MappingNode):
        for key, node in document.value:
            if not isinstance(key, yaml.ScalarNode):
                continue
            if isinstance(node, yaml.ScalarNode):
                found[key.value] = (node.tag != "tag:yaml.org,2002:null"
                                    and bool(node.value.strip()))
            else:
                found[key.value] = bool(node.value)
    missing = [key for key in ("type", "summary") if not found.get(key)]
    return missing, None


seen = set()
stack = []
for rendered, base in ((rendered_index, "docs"), (rendered_features, "docs/design")):
    stack.extend(link_targets(Path(rendered).read_text(encoding="utf-8"), base))
while stack:
    current = stack.pop()
    if current in seen:
        continue
    seen.add(current)
    if current in candidate_set:
        stack.extend(link_targets(
            (root / current).read_text(encoding="utf-8", errors="replace"),
            str(Path(current).parent),
        ))

failed = False
for path in candidates:
    if path not in seen and not coverage_exempt(path):
        print("error: %s is not covered by docs/INDEX.md or docs/design/FEATURES.md; "
              "link it from an index, the start page, or its folder list, or list it "
              "as an exception in scripts/docs/generate-doc-indexes.sh" % path,
              file=sys.stderr)
        failed = True
    if not frontmatter_exempt(path):
        missing, reason = frontmatter_missing(path)
        if missing:
            detail = "missing: %s" % ", ".join(missing)
            if reason:
                detail = "%s; %s" % (detail, reason)
            print("error: %s needs %s frontmatter (%s)"
                  % (path, " and ".join(missing) if len(missing) == 2 else missing[0],
                     detail), file=sys.stderr)
            failed = True

sys.exit(1 if failed else 0)
PY
}

write_or_check() {
  local generated="$1"
  local target="$2"
  local display="${target#"$repo_root/"}"

  if cmp -s "$generated" "$target"; then
    if [[ "$check_only" -eq 1 ]]; then
      echo "verified $display"
    else
      echo "unchanged $display"
    fi
    return 0
  fi

  if [[ "$check_only" -eq 1 ]]; then
    echo "error: $display is stale; run scripts/docs/generate-doc-indexes.sh" >&2
    return 1
  fi

  if ! cp "$generated" "$target"; then
    echo "error: failed to update $display" >&2
    return 1
  fi
  echo "updated $display"
}

check_docs_root || exit 1
check_runbook_names || exit 1

# Git's view of docs/: tracked files, plus untracked files Git does not ignore. It is read
# here, outside any conditional, so a failed query stops the run before anything renders
# or is written. Inside an `if !` test Bash ignores errexit, so a query there would read
# as "not visible" and drop rows without a word. Names are NUL-separated so Git does not
# quote non-ASCII or special characters. A shell variable cannot hold NUL, and a path may
# itself contain a newline, so each record is escaped onto its own line before the matches
# above. The listing is a file, not a pipe, so the status here is git's own.
git_visible_file="$(mktemp "${TMPDIR:-/tmp}/orbit-doc-indexes-visible.XXXXXX")"
git -C "$repo_root" ls-files -z --cached --others --exclude-standard -- docs >"$git_visible_file" || {
  rm -f "$git_visible_file"
  echo "error: git ls-files failed under $repo_root, so the doc indexes cannot tell which files Git sees" >&2
  exit 1
}
git_visible_lines=""
while IFS= read -r -d '' visible_path || [[ -n "$visible_path" ]]; do
  if [[ -z "$visible_path" ]]; then
    continue
  fi
  git_visible_lines+="$(escape_visible_path "$visible_path")"$'\n'
done <"$git_visible_file"
rm -f "$git_visible_file"
git_visible_lines=$'\n'"$git_visible_lines"

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/orbit-doc-indexes.XXXXXX")"
trap 'rm -rf "$tmp_dir"' EXIT

render_index "$tmp_dir/INDEX.md"
render_features "$tmp_dir/FEATURES.md"

result=0
if [[ "$check_only" -eq 1 ]]; then
  check_docs_coverage || result=1
fi
write_or_check "$tmp_dir/INDEX.md" "$docs_dir/INDEX.md" || result=1
write_or_check "$tmp_dir/FEATURES.md" "$design_dir/FEATURES.md" || result=1
corpus_args=()
if [[ "$check_only" -eq 1 ]]; then
  corpus_args+=(--check)
fi
if [[ -d "$repo_root/docs/agents/corpus" ]]; then
  python3 "$repo_root/scripts/history/agent-corpus.py" --repo-root "$repo_root" ${corpus_args[@]+"${corpus_args[@]}"} || result=1
fi
exit "$result"
