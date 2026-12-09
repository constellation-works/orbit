#!/bin/sh
# agent-context.sh — the portable check for STD-11 Agent context files.
#
# Enforces STD-11 §R1, §R3, §R4, §R8, §R10, §R11, §R16, §R17, §R19, §R20 and §R25: it walks each
# skill directory and each repository instruction file (AGENTS.md, CLAUDE.md, GEMINI.md). What a
# rule says beyond what a script can count (what a description says, whether a link's condition
# is stated) stays with the reviewer, as STD-11's checks.md says.
#
# Runs from the repository root (Canon's generated check.sh starts it there), reads only the working tree, needs only POSIX sh and awk, and
# prints one line per finding as `STD-11 §Rn <path>: <what>`.
# Exit status: 0 = clean, 1 = findings, 2 = cannot run.
#
# A repository may list vendor and mirror roots, one per line, in `.standards-skill-excludes`.

set -u

for tool in awk sed tr head wc find sort; do
  command -v "$tool" >/dev/null 2>&1 || { printf 'STD-11 check: cannot run: %s is not installed\n' "$tool" >&2; exit 2; }
done

status=0

repository_files() {
  if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git ls-files -z --cached --others --exclude-standard | tr '\0' '\n' | sed 's|^|./|'
  else
    find . -name .git -prune -o \( -type f -o -type l \) -print
  fi
}
not_excluded() {
  path=${1#./}
  if [ -f .standards-skill-excludes ]; then
    while IFS= read -r exclude || [ -n "$exclude" ]; do
      exclude=${exclude#./}; exclude=${exclude%/}
      case "$exclude" in ('' | \#*) continue ;; esac
      case "$path" in ("$exclude" | "$exclude"/*) return 1 ;; esac
    done < .standards-skill-excludes
  fi
  return 0
}

paragraph_check() {
  LC_ALL=C awk -v file="$1" -v standard="$2" -v rule="$3" '
        # Count characters, not bytes: run in the C locale, then drop UTF-8 continuation bytes.
        function chars(s,   t) { t=s; return length(s) - gsub(/[\200-\277]/, "", t) }
        function flush() {
          if (size > 500) printf "STD-%s §%s %s: line %d: %d characters, limit 500\n", standard, rule, file, start, size
          size=0
        }
        {
          line=$0; sub(/\r$/, "", line)
          if (standard == "11" && NR == 1 && line == "---") { fm=1; next }
          if (fm) { if (line == "---") fm=0; next }
          # Tooling-managed blocks: the legacy sync block and the block Canon writes.
          # A marker counts only outside fences and on its own line, so a literal marker
          # in an example never opens managed mode and the prose after the example stays
          # subject to the limit.
          bare=line; sub(/^[ \t]+/, "", bare); sub(/[ \t]+$/, "", bare)
          if (!managed && !fence && bare == "<!-- constellation-standards:begin -->") { flush(); managed="<!-- constellation-standards:end -->"; next }
          if (!managed && !fence && bare == "<!-- canon:begin -->") { flush(); managed="<!-- canon:end -->"; next }
          if (managed) { if (bare == managed) managed=""; next }
          if (fence) {
            closing=line; sub(/^[ \t]*/, "", closing)
            if (substr(closing, 1, length(fence)) == fence && substr(closing, length(fence)+1) ~ /^[ \t]*$/) fence=""
            next
          }
          opening=line; sub(/^[ \t]*/, "", opening)
          if (opening ~ /^```+[^`]*$/ || opening ~ /^~~~/) {
            flush(); char=substr(opening,1,1); fence=""
            while (substr(opening,length(fence)+1,1) == char) fence=fence char
            next
          }
          if (line ~ /^[ \t]*$/ || line ~ /^[ \t]*#/ || line ~ /^[ \t]*\|/) { flush(); next }
          if (line ~ /^[ \t]*([-+*]|[0-9]+[.)])[ \t]+/) flush()
          if (!size) start=NR
          if (size) size++
          size+=chars(line)
        }
        END { flush() }' "$1"
}

# check_links FILE CONTEXT_ROOT — a markdown link resolves against FILE's directory only; a backticked
# token is checked as a repository path only when its first segment exists as a directory beside
# FILE, at the repository root, or at CONTEXT_ROOT (the directory holding the context file).
check_links() {
  awk '
    { line=$0; t=line; sub(/^[ \t]*/, "", t)
      if (fence) { if (substr(t,1,length(fence))==fence && substr(t,length(fence)+1) ~ /^[ \t]*$/) fence=""; next }
      if (t ~ /^```+[^`]*$/ || t ~ /^~~~/) { c=substr(t,1,1); fence=""; while (substr(t,length(fence)+1,1)==c) fence=fence c; next }
      s=line; while (match(s,/\[[^]]+\]\([^)]*\)/)) { p=substr(s,RSTART,RLENGTH); sub(/^[^]]*\]\(/,"",p); sub(/\)$/, "", p); sub(/[ \t]+.*/,"",p); gsub(/^<|>$/,"",p); print "M\t" p; s=substr(s,RSTART+RLENGTH) }
      s=line; while (match(s,/`[^`]+`/)) { p=substr(s,RSTART+1,RLENGTH-2); if (p ~ /^([.a-zA-Z0-9_-]+\/)+[.a-zA-Z0-9_-]+$/) print "T\t" p; s=substr(s,RSTART+RLENGTH) }
    }' "$1" | while IFS="$(printf '\t')" read -r kind link; do
    link=${link%%#*}; link=${link%%\?*}; link=${link#./}
    case "$link" in (''|/*|*://*|mailto:*|\$*) continue ;; esac
    if [ "$kind" = T ]; then
      case "$link" in
        ../*)
          # A leading ../ climbs out of FILE's directory: the first segment after the climb is the one gated.
          rest=$link; resolved_dir=${1%/*}; [ "$resolved_dir" = "$1" ] && resolved_dir=.
          while [ "${rest#../}" != "$rest" ]; do rest=${rest#../}; resolved_dir=$resolved_dir/..; done
          first=${rest%%/*}
          [ -d "$resolved_dir/$first" ] || [ -d "${1%/*}/$first" ] || [ -d "$first" ] || [ -d "$2/$first" ] || continue ;;
        */*)
          first=${link%%/*}
          [ -d "${1%/*}/$first" ] || [ -d "$first" ] || [ -d "$2/$first" ] || continue ;;
      esac
    fi
    if [ -e "${1%/*}/$link" ] || { [ "$kind" = T ] && { [ -e "$link" ] || [ -e "$2/$link" ]; }; }; then :
    else printf 'STD-11 §R17 %s: %s resolves 0, required 1\n' "$1" "$link"; fi
  done
}

# Instruction files: STD-11 §R20, §R11, §R25 and §R17.
report() { if [ -n "$1" ]; then printf "%s\n" "$1"; status=1; fi; }

  findings=$(repository_files | while IFS= read -r file; do
    not_excluded "$file" || continue
    case "${file##*/}" in (AGENTS.md | CLAUDE.md | GEMINI.md) ;; (*) continue ;; esac
    [ -f "$file" ] || [ -L "$file" ] || continue
    dir=${file%/*}; name=${file##*/}; source=$dir/AGENTS.md
    if [ "$name" != AGENTS.md ]; then
      if [ ! -f "$source" ] || [ -L "$source" ]; then
        printf 'STD-11 §R20 %s: source files 0, required 1\n' "$file"
      elif [ -L "$file" ]; then
        if [ ! "$file" -ef "$source" ]; then
          printf 'STD-11 §R20 %s: links to source 0, required 1\n' "$file"
        fi
      elif [ "$(head -n 1 "$file" | tr -d "\r")" != '@AGENTS.md' ]; then
        printf 'STD-11 §R20 %s: imports 0, required 1\n' "$file"
      fi
    elif [ -L "$file" ]; then
      printf 'STD-11 §R20 %s: regular source files 0, required 1\n' "$file"
    fi
    if [ ! -L "$file" ] && [ -f "$file" ]; then
      paragraph_check "$file" 11 R11
    fi
    check_links "$file" .
    if [ "$name" = AGENTS.md ] && [ -f "$file" ] && [ ! -L "$file" ]; then
      bytes=$(wc -c < "$file")
      for provider in "$dir/CLAUDE.md" "$dir/GEMINI.md"; do
        if [ -f "$provider" ] && [ ! -L "$provider" ] &&
           [ "$(head -n 1 "$provider" | tr -d "\r")" = '@AGENTS.md' ]; then
          # Each provider loads only its own import; check each stack separately.
          total=$((bytes + $(wc -c < "$provider")))
          limit=4000; [ "$dir" = . ] && limit=8000
          [ "$total" -le "$limit" ] || printf 'STD-11 §R25 %s: with %s, %d bytes, limit %d\n' "$file" "$provider" "$total" "$limit"
        fi
      done
      limit=4000; [ "$dir" = . ] && limit=8000
      [ "$bytes" -le "$limit" ] || printf 'STD-11 §R25 %s: %d bytes, limit %d\n' "$file" "$bytes" "$limit"
    fi
  done)
report "$findings"

# Skills: STD-11 §R1, §R3, §R4, §R8, §R10, §R11, §R16, §R17 and §R19, on the same git-known walk.
  findings=$(repository_files | while IFS= read -r skill; do
    case "$skill" in (*/SKILL.md) ;; (*) continue ;; esac
    [ -f "$skill" ] && not_excluded "$skill" || continue
    dir=${skill%/SKILL.md}; skillname=${dir##*/}
    skill_parent=${dir%/*}
    case "$skill_parent" in
      (.orbit-plugin/skills|*/.orbit-plugin/skills)
        manifest="${skill_parent%/skills}/plugin.yaml"
        if [ -f "$manifest" ]; then
          namespace=$(awk '
            /^metadata:[ \t]*(#.*)?$/ { metadata=1; next }
            metadata && /^[^ \t#]/ { exit }
            metadata && /^[ \t]+name:[ \t]*/ {
              sub(/^[ \t]+name:[ \t]*/, ""); sub(/[ \t]+#.*/, "");
              sub(/[ \t]+$/, ""); gsub(/^["\047]|["\047]$/, ""); print; exit
            }' "$manifest")
          skillname="$namespace-$skillname"
        fi ;;
    esac
    LC_ALL=C awk -v file="$skill" -v expected="$skillname" '
      function chars(s, t) { t=s; return length(s)-gsub(/[\200-\277]/,"",t) }
      NR==1 && $0=="---" { fm=1; next }
      fm && $0=="---" { fm=0; donefm=1; next }
      fm {
        if ($0 ~ /^name:[ \t]*/) { name=$0; sub(/^name:[ \t]*/,"",name); gsub(/^["\047]|["\047]$/, "", name) }
        if (continuation && $0 ~ /^[ \t]+/) { part=$0; sub(/^[ \t]+/,"",part); desc=desc (length(desc)?" ":"") part; next }
        continuation=0
        if ($0 ~ /^description:[ \t]*/) { desc=$0; sub(/^description:[ \t]*/,"",desc); gsub(/^["\047]|["\047]$/, "", desc); if (desc ~ /^[>|][-+]?$/) { desc=""; continuation=1 } }
        next
      }
      END {
        if (!donefm) { name=""; desc="" }
        n=chars(name); d=chars(desc)
        if (name != expected || n<1 || n>64 || name !~ /^[a-z0-9]+(-[a-z0-9]+)*$/ || name ~ /anthropic|claude/) printf "STD-11 §R3 %s: name %s, %d characters, required installed name %s and 1..64 valid characters\n",file,name,n,expected
        if (d<1 || d>1024) printf "STD-11 §R4 %s: description %d characters, limit 1..1024\n",file,d
        if (NR>500) printf "STD-11 §R16 %s: %d lines > 500\n",file,NR
      }' "$skill"
    paragraph_check "$skill" 11 R11
    bytes=$(wc -c < "$skill"); [ "$bytes" -le 16000 ] || printf 'STD-11 §R16 %s: %d bytes, limit 16000\n' "$skill" "$bytes"
    repository_files | while IFS= read -r file; do
      case "$file" in ("$dir"/*) ;; (*) continue ;; esac
      [ -f "$file" ] && not_excluded "$file" || continue
      rel=${file#"$dir"/}
      # A nested skill owns its own files, not its ancestor's layout.
      parent=${file%/*}; nested=0
      while [ "$parent" != "$dir" ] && [ "$parent" != . ]; do
        if [ -f "$parent/SKILL.md" ]; then nested=1; break; fi
        parent=${parent%/*}
      done
      [ "$nested" -eq 0 ] || continue
      case "$rel" in
        (SKILL.md) ;;
        (references/*|scripts/*|assets/*)
          if ! awk -v target="$rel" '
            { s=$0; t=s; sub(/^[ \t]*/,"",t)
              if (fence) { if (substr(t,1,length(fence))==fence && substr(t,length(fence)+1) ~ /^[ \t]*$/) fence=""; next }
              if (t ~ /^```+[^`]*$/ || t ~ /^~~~/) { c=substr(t,1,1); fence=""; while (substr(t,length(fence)+1,1)==c) fence=fence c; next }
              while (match(s,/\[[^]]+\]\([^)]*\)/)) { p=substr(s,RSTART,RLENGTH); sub(/^[^]]*\]\(/,"",p); sub(/\)$/, "", p); sub(/[ \t]+.*/,"",p); gsub(/^<|>$/,"",p); sub(/^\.\//,"",p); sub(/#.*/,"",p); if (p==target) found=1; s=substr(s,RSTART+RLENGTH) } }
            END { exit !found }' "$skill"; then
            printf 'STD-11 §R8 %s: links 0, required 1\n' "$file"
            printf 'STD-11 §R10 %s: links 0, required 1\n' "$file"
          fi ;;
        (evals/*) ;;
        (*) printf 'STD-11 §R1 %s: allowed locations 0, required 1\n' "$file" ;;
      esac
      case "$rel" in (references/*)
        paragraph_check "$file" 11 R11
        check_links "$file" "$dir"
        bytes=$(wc -c < "$file"); [ "$bytes" -le 16000 ] || printf 'STD-11 §R16 %s: %d bytes, limit 16000\n' "$file" "$bytes"
        LC_ALL=C awk -v file="$file" '
          { t=$0; sub(/^[ \t]*/,"",t)
            if (fence) { if (substr(t,1,length(fence))==fence && substr(t,length(fence)+1) ~ /^[ \t]*$/) fence=""; next }
            if (t ~ /^```+[^`]*$/ || t ~ /^~~~/) { c=substr(t,1,1); fence=""; while (substr(t,length(fence)+1,1)==c) fence=fence c; next }
          }
          NR<=30 && $0 ~ /^[ \t]*[-*+] +\[/ { text=text "\n" $0 }
          /^#{2,6}[ \t]+/ { heading=$0; sub(/^#+[ \t]+/,"",heading); sub(/[ \t]+#+[ \t]*$/, "",heading); heading=tolower(heading); if (heading ~ /^[ \t]*contents[ \t]*$/) next; gsub(/[^a-z0-9 _-]/,"",heading); gsub(/ /,"-",heading); if (!(heading in headings)) { headings[heading]=1; total++ } }
          END { if (NR>100) { for (h in headings) if (index(text,"](#" h ")")) found++; if (!total || found<total) printf "STD-11 §R10 %s: contents links %d, required %d for %d lines (limit 100)\n",file,found,total,NR } }' "$file" ;;
      esac
    done
    cases=$(repository_files | while IFS= read -r evalfile; do
      case "$evalfile" in ("$dir"/evals/*) ;; (*) continue ;; esac
      [ -f "$evalfile" ] && not_excluded "$evalfile" || continue
      awk '
        { text=text $0 "\n"; if ($0 ~ /^[ \t]*([-*+] |[0-9]+[.)] |#{1,6} )/) lines++ }
        END {
          if (text ~ /^[ \t\r\n]*[{\[]/) {
            if (text ~ /^[ \t\r\n]*\[/) sub(/^[ \t\r\n]*/,"",text)
            else if (match(text,/"cases"[ \t\r\n]*:[ \t\r\n]*\[/)) text=substr(text,RSTART+RLENGTH-1)
            else { print 0; exit }
            depth=0; quoted=0; escaped=0; started=0; count=0
            for (i=1;i<=length(text);i++) {
              c=substr(text,i,1)
              if (quoted) { if (escaped) escaped=0; else if (c=="\\") escaped=1; else if (c=="\"") quoted=0; continue }
              if (c=="\"") { quoted=1; if (depth==1) started=1; continue }
              if (c=="[" || c=="{") { if (depth==1) started=1; depth++; continue }
              if (c=="]" || c=="}") { depth--; if (depth==0) { if (started) count++; break }; continue }
              if (depth==1 && c==",") { if (started) count++; started=0 }
              else if (depth==1 && c !~ /[ \t\r\n]/) started=1
            }
            print count
          } else print lines+0
        }' "$evalfile"
    done | awk 'BEGIN { max=0 } $1>max { max=$1 } END { print max }')
    [ "$cases" -ge 3 ] || printf 'STD-11 §R19 %s/evals/: %d cases, required 3\n' "$dir" "$cases"
    check_links "$skill" "$dir"
  done)
report "$findings"

exit "$status"
