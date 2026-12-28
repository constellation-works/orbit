# Authoring a task: Rust parent module declarations

Contents:

- [Rust parent module declarations](#rust-parent-module-declarations)
  - [Deterministic parent-declaration check](#deterministic-parent-declaration-check)

## Rust parent module declarations

When a task creates or moves a Rust source file or module directory under `src/`
(including `src/**/tests/*.rs` under the sibling-test layout), a `dir:` or child
`file:` selector grants only the child path itself — it does not authorize or
lock the enclosing parent module files (`main.rs`, `lib.rs`, `mod.rs`, or
`<dir>.rs`) needed to declare `mod <child>;` (or `#[path = "..."]`) so the crate
compiles and stays free of orphan modules.

Skip this check only for Cargo-discovered entrypoints (`src/lib.rs`,
`src/main.rs`, `src/bin/*.rs`, `src/bin/*/main.rs`, and crate-root `tests/*.rs`
integration binaries).

Starting from each new or moved Rust module destination at the pinned base
revision, trace its parent declaration chain upward until reaching an existing
file already reachable from the crate root. For each missing or unwired parent
declaration on that chain, resolve it under exactly one of these three cases:

1. **New child module needing a new parent (owned by this task):** neither the
   immediate parent (`<dir>/mod.rs` or `<dir>.rs`) nor a verified predecessor
   supplies it at the pinned revision.
   - Choose the single exact parent path matching the crate layout or approved
     design (`<dir>/mod.rs` or `<dir>.rs`; never list both or guess). If the
     parent layout cannot be determined, do not file: record an evidence gap
     instead.
   - Add `file:<parent-path>` to `context_files`, keep walking up to declare the
     existing enclosing file (`src/lib.rs`, `src/main.rs`, or an existing
     `mod.rs`) as a verified existing `file:` selector (or add each intermediate
     missing parent the same way), and pass `allow_missing_context: true` so
     every new selector receives an explicit `context_creation_authorized`
     grant.
     - Confirm in `orbit.task.show` history that both the child and every
       self-owned new parent appear in the grant.
2. **Existing parent needing wiring:** the declaration file (`main.rs`, `lib.rs`,
   `mod.rs`, or `<dir>.rs`) already exists at the pinned revision and does not
   yet declare `mod <child>;` (or the `#[path = "..."]` attribute or re-exports
   required to reach the child).
   - Declare that existing parent as a verified existing `file:` selector in
     `context_files` and explain the wiring edit in the description. Never
     request a creation grant for an existing file, and omit the selector when
     the parent already declares the child.
3. **Verified predecessor supplying the parent (owned by another task):** the
   parent declaration file does not exist at the pinned revision, and another
   task owns creating it.
   - **Never grant a path owned by another task** and never assume ownership
     from a task title or prose reference alone.
     - Inspect the candidate predecessor with `orbit.task.show` to confirm both
       that it is recorded in this task's `dependencies` and that either it is
       already `done` and the parent is present at `<rev>` (re-classify as
       case 2) or its own `context_files` and `context_creation_authorized`
       history explicitly cover creating that exact parent selector and wiring
       its enclosing root.
     - A `done` status is not evidence that the parent exists at `<rev>`:
       `orbit.task.show` reads the live record and takes no Git revision. Run
       Step 1 at `<rev>`. Exit status 0, 1 or 3 proves the parent is present
       there, so the case 2 rules decide how to declare it. Exit status 4
       proves it is absent there whatever the predecessor's status, so it is
       not an existing file.
     - While `<rev>` lacks the parent, either re-pin the check to a revision
       that contains it and rerun Step 1 there, or leave the parent to the
       predecessor's creation grant, as the rules below require.
   - If the predecessor is missing from `dependencies`, add it to `dependencies`.
     If its grants do not cover creating the parent, it is not a verified
     supplier: update or coordinate the owning predecessor first, or record an
     evidence gap rather than duplicating the creation grant here.
   - When verified, omit the predecessor-owned parent from this task's creation
     grants, name the predecessor task ID and supplied parent path under `##
     Scope and prerequisites` in the description, and keep the blocking edge in
     `dependencies`.
     - If this task must also wire its own `mod <child>;` line into that parent
       after the predecessor lands, record that wiring dependency in `## Scope
       and prerequisites` so execution and re-piloting wire it as an existing
       file once the predecessor lands without creating a duplicate creation
       grant.

### Deterministic parent-declaration check

Run this fixed check at the pinned base revision `<rev>` (for example `HEAD`)
before calling `orbit.task.add` and again after filing:

1. **Check parent existence and existing declarations at `<rev>`:**

   ```sh
   git ls-tree --full-tree -r --name-only <rev> -- <crate>/src/lib.rs <crate>/src/main.rs <crate>/src/<parent>.rs <crate>/src/<parent>/mod.rs
   (
     entry=$(git ls-tree --full-tree --name-only <rev> -- <parent-path>) || exit 2
     [ -n "$entry" ] || exit 4
     blob=$(git cat-file blob <rev>:<parent-path>) || exit 2
     printf '%s\n' "$blob" | LC_ALL=C awk -v root=0 -v parent=<parent-path> -v target=<child-path> '
   function norm(path,    n, i, k, part, kept, out) {
     n = split(path, part, "/")
     for (i = 1; i <= n; i++) {
       if (part[i] == "..") k--
       else if (part[i] != "" && part[i] != ".") kept[++k] = part[i]
     }
     for (i = 1; i <= k; i++) out = out (i > 1 ? "/" : "") kept[i]
     return out
   }
   function blank(n) { return sprintf("%" n "s", "") }
   # The first comma-separated item of an attribute list, without its comma.
   function item(list,    i, c, depth) {
     for (i = 1; i <= length(list); i++) {
       c = substr(list, i, 1)
       if (index("([{", c)) depth++
       else if (index(")]}", c)) { if (!depth--) break }
       else if (c == "," && !depth) break
     }
     return substr(list, 1, i - 1)
   }
   # A cfg predicate: 1 always true, 0 always false, 2 depends on the build.
   function holds(pred,    kind, arg, value, result) {
     if (pred == "true") return 1
     if (pred == "false") return 0
     if (pred !~ /^(all|any|not)\(/) return 2
     kind = substr(pred, 1, 3); pred = substr(pred, 5)
     result = (kind == "all")
     while ((arg = item(pred)) != "") {
       pred = substr(pred, length(arg) + 2)
       value = holds(arg)
       if (kind == "not") return value == 2 ? 2 : !value
       if (value == (kind == "any")) return value
       if (value == 2) result = 2
     }
     return result
   }
   # Record one path rustc may load: 1 is the target, 0 is not, 2 is unreadable.
   function candidate(hit) {
     if (hit) some = 1
     if (hit != 1) every = 0
   }
   # Apply one attribute; state is 1 when it is active, 2 when that is unknown.
   function apply(attr, state,    arg, value, id) {
     if (attr ~ /^cfg_attr\(/) {
       attr = substr(attr, 10); arg = item(attr); value = holds(arg)
       if (!value) return
       if (value == 2) state = 2
       while (1) {
         attr = substr(attr, length(arg) + 2)
         if ((arg = item(attr)) == "") return
         apply(arg, state)
       }
     }
     if (attr ~ /^cfg\(/ && state == 1 && !holds(item(substr(attr, 5)))) dead = 1
     if (attr ~ /^path=/ && !settled) {
       id = substr(attr, 7) + 0
       if (attr !~ /^path="[0-9]+"$/ || escaped[id] || literal[id] ~ /^\//) candidate(2)
       else candidate(norm(base "/" literal[id]) == target)
       settled = (state == 1)
     }
   }
   BEGIN {
     quote = sprintf("%c", 39)
     base = parent
     if (!sub(/\/[^\/]*$/, "", base)) base = ""
     if (parent ~ /(^|\/)mod\.rs$/ || parent ~ /(^|\/)src\/(lib|main)\.rs$/) root = 1
     if (parent ~ /(^|\/)src\/bin\/[^\/]*(\/main)?\.rs$/) root = 1
     if (parent !~ /(^|\/)src\// && parent ~ /(^|\/)(tests|benches|examples)\/[^\/]*(\/main)?\.rs$/) root = 1
     dir = parent
     if (root) dir = base
     else sub(/\.rs$/, "", dir)
     target = norm(target)
   }
   {
     # code drops comments and replaces each string with its number in quotes.
     code = ""
     for (i = 1; i <= length($0); i += size) {
       c = substr($0, i, 1); pair = substr($0, i, 2); size = 1
       if (comment) {
         if (pair == "*/") { comment--; size = 2 }
         else if (pair == "/*") { comment++; size = 2 }
         code = code blank(size)
       } else if (until != "") {
         if (substr($0, i, length(until)) == until) {
           size = length(until); until = ""; code = code "\"" strings "\""
         } else {
           if (!raw && c == "\\") { size = 2; escaped[strings] = 1 }
           literal[strings] = literal[strings] substr($0, i, size)
         }
       } else if (pair == "//") break
       else if (pair == "/*") { comment = 1; size = 2; code = code "  " }
       else if (c == "r" && match(substr($0, i), /^r#*"/)) {
         size = RLENGTH; raw = 1; until = "\"" substr($0, i + 1, size - 2); literal[++strings] = ""
       } else if (c == "\"") { raw = 0; until = c; literal[++strings] = "" }
       else if (c == quote) {
         if (substr($0, i + 1, 1) == "\\") size = index(substr($0, i + 3), quote) + 3
         else if (substr($0, i + 2, 1) == quote) size = 3
         code = code blank(size)
       } else code = code c
     }
     if (until != "") literal[strings] = literal[strings] "\n"
     if (code ~ /^[ \t]*$/) next
     if (open || code ~ /^[ \t]*#\[/) {
       attrs = attrs code
       open += gsub(/\[/, "[", code) - gsub(/\]/, "]", code)
       if (!open && code !~ /\][ \t]*$/) attrs = ""
       next
     }
     if (code ~ /^(pub(\([^)]*\))?[ \t]+)?mod[ \t]+[^ \t;{]+[ \t]*;/) {
       name = code
       sub(/[ \t]*;.*$/, "", name); sub(/^.*mod[ \t]+(r#)?/, "", name)
       some = dead = settled = 0; every = 1
       gsub(/[ \t]/, "", attrs)
       while (attrs ~ /^#\[/) {
         attr = item(substr(attrs, 3)); attrs = substr(attrs, length(attr) + 4)
         apply(attr, 1)
       }
       if (!settled) candidate(norm(dir "/" name ".rs") == target || norm(dir "/" name "/mod.rs") == target)
       if (!dead && some) { if (every) found = 1; else unresolved = 1 }
     }
     attrs = ""
   }
   END {
     if (found) exit 0
     if (!unresolved) exit 1
     print "unresolved: " parent " may declare " target ", depending on the build configuration or an unreadable path"
     exit 3
   }'
   )
   ```

   `<parent-path>` and `<child-path>` are repository-relative. `<child-path>`
   is the new or moved source file (`<dir>/mod.rs` for a module directory).
   Change `root=0` to `root=1` when the parent's children live beside it for a
   reason its path does not show: `Cargo.toml` names it as a target `path`, it is
   a build script, or it is itself loaded through a `#[path = "..."]`. Default
   Cargo roots and `mod.rs` need no change.

   - Exit status 0: a live declaration in the parent resolves to `<child-path>`.
   - Exit status 1: the parent was read and none does.
   - Exit status 3: unresolved. A declaration may resolve to `<child-path>`, but
     that depends on a `cfg_attr` predicate such as `unix` or `feature = "x"`, or
     on a `path` value the check cannot read (escaped, absolute or not a string
     literal).
   - Exit status 4: `<rev>` was read and holds no `<parent-path>`.
   - Any other status is a failed check, not an answer: an invalid `<rev>` or an
     unreadable Git object exits 2. Fix the lookup and rerun; do not classify the
     parent as unwired or absent. Likewise, if the listing command fails, its
     missing output does not show that a file is absent.

   The check counts a declaration only when all of these hold:

   - It is a top-level, file-backed `mod <name>;` starting at column 0.
     Rustfmt-formatted code (the `cargo fmt --all -- --check` gate) indents
     items nested in an inline module, and `mod <name> {` is inline.
   - It is live code, not text in a line comment, block comment or string.
   - It resolves to `<child-path>`. Without a `path` attribute that is
     `<name>.rs` or `<name>/mod.rs` where the parent's children live. With one,
     only the attribute's value counts, relative to the parent file's directory.
     A `path` inside `cfg_attr` counts when its predicate always holds and is
     ignored when it never does; the check evaluates `all`, `any`, `not`, `true`
     and `false`.
   - No `cfg` on it is always false. Any other `cfg` does not matter: the parent
     already holds the declaration.

   Do not replace the check with a text search: a match inside a block comment,
   or above a `#[path = "..."]` that points elsewhere, would wrongly skip the
   parent's wiring.

   Exit status 4 (absent parent) requires either case 1 (new parent owned here)
   or case 3 (verified predecessor); exit status 1 (existing, unwired parent)
   requires case 2 (existing `file:` selector).

   For exit status 3, neither omit nor add the parent selector on the status
   alone. Read the declaration against the features and targets the crate builds:
   if one of them selects `<child-path>`, the parent already declares it; if none
   does, use case 2. If that evidence does not settle it, do not file: record an
   evidence gap.
2. **Verify every claimed predecessor before omitting a missing parent:**

   ```sh
   orbit tool run orbit.task.show --input '{"id":"<predecessor-id>","fields":["id","status","dependencies","context_files","history"]}'
   ```

   Confirm `<predecessor-id>` is listed in this task's `dependencies` and its
   `context_files` plus latest `context_creation_authorized` history entry
   explicitly cover `file:<parent-path>`. Its `status` does not stand in for
   this: a `done` predecessor never omits a parent that step 1 finds absent at
   `<rev>`.
3. **Confirm filed grants and non-duplication after `orbit.task.add` or `orbit.task.update`:**

   ```sh
   orbit tool run orbit.task.show --input '{"id":"<filed-id>","fields":["context_files","dependencies","history"]}'
   ```

   Verify that every self-owned new child and new parent appears once in
   `context_files` and in the latest `context_creation_authorized` history
   entry, every existing parent needing wiring appears as an existing `file:`
   selector, and no predecessor-owned parent carries a duplicate creation grant
   on this task.
