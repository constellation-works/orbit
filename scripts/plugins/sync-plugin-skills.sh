#!/usr/bin/env bash
# Materialize the agent plugin skill tree from Orbit's canonical embedded assets.
# Every directory directly under assets/skills is mirrored unless its name starts
# with `_`; the compiled binary separately embeds its explicit file list in
# DEFAULT_SKILL_FILES (`crates/orbit-core/src/app/skill/catalog.rs`).
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
source_root="$repo_root/crates/orbit-core/assets/skills"
target_root="$repo_root/plugin/skills"

skill_dirs=()
# Entry names are taken with parameter expansion, not `$(basename ...)`: command
# substitution strips trailing newlines, which would alias `orbit<LF>` to `orbit`
# and turn a newline-only name into an empty path (ORB-26165).
# nullglob: an empty or missing source must not leave the literal glob as an
# entry. That entry fails as a missing SKILL.md and never reaches "no skills found".
shopt -s nullglob
for entry in "$source_root"/*/; do
  name="${entry%/}"
  name="${name##*/}"
  [[ "$name" == _* ]] && continue
  if [[ ! -f "$entry/SKILL.md" ]]; then
    echo "sync-plugin-skills: canonical skill is missing: ${entry}SKILL.md" >&2
    exit 1
  fi
  skill_dirs+=("$name")
done
shopt -u nullglob

if [[ "${#skill_dirs[@]}" -eq 0 ]]; then
  echo "sync-plugin-skills: no skills found under $source_root" >&2
  exit 1
fi

target_entries=()
if [[ -d "$target_root" ]]; then
  for entry in "$target_root"/* "$target_root"/.[!.]* "$target_root"/..?*; do
    [[ -e "$entry" || -L "$entry" ]] || continue
    target_entries+=("${entry##*/}")
  done
fi

if [[ "${1:-}" == "--check" ]]; then
  if [[ "$#" -ne 1 ]]; then
    echo "usage: $0 [--check]" >&2
    exit 2
  fi
  drifted=0
  for name in "${skill_dirs[@]}"; do
    if ! diff -qr "$source_root/$name" "$target_root/$name" >/dev/null 2>&1; then
      echo "sync-plugin-skills: plugin/skills/$name drifted from crates/orbit-core/assets/skills/$name" >&2
      diff -ru "$source_root/$name" "$target_root/$name" >&2 || true
      drifted=1
    fi
  done
  for name in ${target_entries[@]+"${target_entries[@]}"}; do
    is_canonical=0
    for canonical_name in "${skill_dirs[@]}"; do
      if [[ "$name" == "$canonical_name" ]]; then
        is_canonical=1
        break
      fi
    done
    if [[ "$is_canonical" -eq 0 ]]; then
      echo "sync-plugin-skills: plugin/skills/$name has no matching canonical skill under crates/orbit-core/assets/skills" >&2
      drifted=1
    fi
  done
  if [[ "$drifted" -ne 0 ]]; then
    echo "sync-plugin-skills: remedy: edit crates/orbit-core/assets/skills/, then run scripts/plugins/sync-plugin-skills.sh to regenerate plugin/skills/" >&2
    exit 1
  fi
  echo "sync-plugin-skills: committed plugin skill mirror matches canonical assets"
  exit 0
fi
if [[ "$#" -ne 0 ]]; then
  echo "usage: $0 [--check]" >&2
  exit 2
fi

mkdir -p "$target_root"
for name in ${target_entries[@]+"${target_entries[@]}"}; do
  is_canonical=0
  for canonical_name in "${skill_dirs[@]}"; do
    if [[ "$name" == "$canonical_name" ]]; then
      is_canonical=1
      break
    fi
  done
  if [[ "$is_canonical" -eq 0 ]]; then
    rm -rf -- "$target_root/$name"
  fi
done
for name in "${skill_dirs[@]}"; do
  rm -rf "$target_root/$name"
  cp -R "$source_root/$name" "$target_root/$name"
done

echo "sync-plugin-skills: materialized plugin/skills/{${skill_dirs[*]}} from crates/orbit-core/assets/skills/"
