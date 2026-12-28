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
       already `done` (so the parent is present at the base — re-classify as
       case 2) or its own `context_files` and `context_creation_authorized`
       history explicitly cover creating that exact parent selector and wiring
       its enclosing root.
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
   git ls-tree -r --name-only <rev> -- <crate>/src/lib.rs <crate>/src/main.rs <crate>/src/<parent>.rs <crate>/src/<parent>/mod.rs
   git show <rev>:<parent-path> | LC_ALL=C awk -v parent=<parent-path> -v target=<child-path> '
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
   BEGIN {
     quote = sprintf("%c", 39)
     base = parent
     if (!sub(/\/[^\/]*$/, "", base)) base = ""
     dir = parent
     if (dir ~ /(^|\/)(lib|main|mod)\.rs$/ || dir ~ /(^|\/)src\/bin\/[^\/]*\.rs$/) dir = base
     else sub(/\.rs$/, "", dir)
     target = norm(target)
   }
   {
     # code drops comments and continued strings; bare drops every string too.
     code = bare = ""
     continued = (until != "")
     for (i = 1; i <= length($0); i += size) {
       c = substr($0, i, 1); pair = substr($0, i, 2); size = 1
       if (comment) {
         if (pair == "*/") { comment--; size = 2 }
         else if (pair == "/*") { comment++; size = 2 }
         code = code blank(size); bare = bare blank(size)
       } else if (until != "") {
         closing = 0
         if (!raw && c == "\\") size = 2
         else if (substr($0, i, length(until)) == until) { size = length(until); closing = 1 }
         code = code (continued ? blank(size) : substr($0, i, size)); bare = bare blank(size)
         if (closing) { until = ""; continued = 0 }
       } else if (pair == "//") break
       else if (pair == "/*") { comment = 1; size = 2; code = code "  "; bare = bare "  " }
       else if (c == "r" && match(substr($0, i), /^r#*"/)) {
         size = RLENGTH; raw = 1; until = "\"" substr($0, i + 1, size - 2)
         code = code substr($0, i, size); bare = bare blank(size)
       } else if (c == "\"") { raw = 0; until = c; code = code c; bare = bare " " }
       else if (c == quote) {
         if (substr($0, i + 1, 1) == "\\") size = index(substr($0, i + 3), quote) + 3
         else if (substr($0, i + 2, 1) == quote) size = 3
         code = code blank(size); bare = bare blank(size)
       } else { code = code c; bare = bare c }
     }
     if (code ~ /^[ \t]*$/) next
     if (open || code ~ /^[ \t]*#\[/) {
       attrs = attrs " " code
       open += gsub(/\[/, "", bare) - gsub(/\]/, "", bare)
       if (!open && code !~ /\][ \t]*$/) attrs = ""
       next
     }
     if (code ~ /^(pub(\([^)]*\))?[ \t]+)?mod[ \t]+[^ \t;{]+[ \t]*;/) {
       name = code
       sub(/[ \t]*;.*$/, "", name); sub(/^.*mod[ \t]+(r#)?/, "", name)
       if (attrs ~ /[^A-Za-z0-9_]path[ \t]*=/) {
         while (match(attrs, /[^A-Za-z0-9_]path[ \t]*=[ \t]*"[^"]*"/)) {
           value = substr(attrs, RSTART, RLENGTH); attrs = substr(attrs, RSTART + RLENGTH)
           sub(/^[^"]*"/, "", value); sub(/"$/, "", value)
           if (norm(base "/" value) == target) found = 1
         }
       } else if (norm(dir "/" name ".rs") == target || norm(dir "/" name "/mod.rs") == target) found = 1
     }
     attrs = ""
   }
   END { exit !found }'
   ```

   `<parent-path>` and `<child-path>` are repository-relative. `<child-path>`
   is the new or moved source file (`<dir>/mod.rs` for a module directory).
   Exit status 0 means a live declaration in the parent resolves to
   `<child-path>`; exit status 1 means none does. Any other status is a failed
   check, not an answer.

   The check counts a declaration only when all of these hold:

   - It is a top-level, file-backed `mod <name>;` starting at column 0.
     Rustfmt-formatted code (the `cargo fmt --all -- --check` gate) indents
     items nested in an inline module, and `mod <name> {` is inline.
   - It is live code, not text in a line comment, block comment or string.
   - It resolves to `<child-path>`. Without a `path` attribute that is
     `<name>.rs` or `<name>/mod.rs` where the parent's children live. With one,
     including inside `cfg_attr`, only the attribute's value counts, relative
     to the parent file's directory.

   Do not replace the check with a text search: a match inside a block comment,
   or above a `#[path = "..."]` that points elsewhere, would wrongly skip the
   parent's wiring.

   An absent parent with exit status 1 requires either case 1 (new parent owned
   here) or case 3 (verified predecessor); an existing parent with exit status 1
   requires case 2 (existing `file:` selector).
2. **Verify every claimed predecessor before omitting a missing parent:**

   ```sh
   orbit tool run orbit.task.show --input '{"id":"<predecessor-id>","fields":["id","status","dependencies","context_files","history"]}'
   ```

   Confirm `<predecessor-id>` is listed in this task's `dependencies` and its
   `context_files` plus latest `context_creation_authorized` history entry
   explicitly cover `file:<parent-path>`.
3. **Confirm filed grants and non-duplication after `orbit.task.add` or `orbit.task.update`:**

   ```sh
   orbit tool run orbit.task.show --input '{"id":"<filed-id>","fields":["context_files","dependencies","history"]}'
   ```

   Verify that every self-owned new child and new parent appears once in
   `context_files` and in the latest `context_creation_authorized` history
   entry, every existing parent needing wiring appears as an existing `file:`
   selector, and no predecessor-owned parent carries a duplicate creation grant
   on this task.
