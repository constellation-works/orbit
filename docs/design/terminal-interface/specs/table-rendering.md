---
type: design
summary: "Spec: Table Rendering"
last_validated: 2026-12-27
created_date: 2026-08-01
---

# Spec: Table Rendering

In standard table-mode list output, the header is one line and each record is one line. Borders are not drawn, and cells are truncated rather than wrapped. Named detail commands recover truncated values in full; the audited commands are listed in [detail-commands.md](../references/detail-commands.md). Plain output uses escaped tab-separated fields, so `cut -f` yields whole field values.

## Why This Exists

Before [ORB-10567], `build_table` paired `UTF8_BORDERS_ONLY` with `ContentArrangement::DynamicFullWidth`, which wraps overflowing cells. A wrapped row occupies a variable number of lines, which breaks every line-oriented tool an operator would reach for and forces a horizontal rule to act as the row separator. The border is not decoration to be argued about on taste; it is compensation for the wrapping. Removing the wrapping is what makes removing the border safe. Rationale in [Borderless Tables With Truncate-to-Width Rows](../4_decisions.md#borderless-tables-with-truncate-to-width-rows).

## 1. Structure

- **Header.** One row, uppercase, dim, no rule beneath it. Present in `table` mode; absent in the plain (piped) form so consumers need not skip a line, unless the global `--header` asks for it there. Suppress the header when the result set is empty — print the empty-state line from §6 instead.
- **Body.** One line per record. No leading indent, no outer border, no column separators.
- **Gutter.** Exactly two spaces between columns. Padding is spaces only; never tabs in `table` mode.
- **Plain field encoding.** The plain form separates fields with a tab and records with a line feed, so a value may contain neither. Each plain field is escaped: a backslash becomes `\\`, a tab `\t`, a line feed `\n`, and a carriage return `\r`. The backslash is escaped first, so every backslash in plain output starts one of these escapes. Every other control character, and every invisible or bidirectional formatting character, is written as a `\u{hex}` escape; the set is `is_unsafe_terminal_char` in `orbit-types`. ESC is `\u{1b}` and U+202E is `\u{202e}`. A title stored as `first line`⏎`second`⇥`field` is piped as the single field `first line\nsecond\tfield`. A value with none of these characters renders unchanged, and the escape is reversible: a reader decodes `\\`, `\t`, `\n`, `\r` and `\u{…}` back to the stored value.
- **Table cell encoding.** In `table` mode each header and cell is escaped before its width is measured and before any truncation (§2, §4). Control and formatting characters take the same `\t`, `\n`, `\r` and `\u{hex}` forms, but a backslash is left as it is, so table text is for reading and does not reverse. A tab counts as two display columns, and a `…` cut falls in the escaped text.
- **Stored content.** `json` and `ndjson` carry the stored value unchanged, with no escaping, at any width; they take a separate serialization path. The escapes above apply to the human `table` and plain forms. The `table` rendering keeps its one-line truncation (§4).
- **No table footer.** Counts, totals, and pagination hints are presented separately from table rows, never as records in the table body. For the aggregate `orbit doctor --all` report, the human status and count notices go to stderr in table and plain modes. A failing `--all` run also writes its count to stderr in JSON and NDJSON; a healthy or warning-only `--all` run's summary notices add nothing to JSON/NDJSON stderr. The default short findings report prints its count line on stdout with no stderr count or healthy notice. JSON stdout is then an array of check rows, while NDJSON adds a structured summary record after those rows. A named check (`orbit doctor --check <name>`) is not the aggregate report: JSON returns the one check as a single object and NDJSON as a single record, with no summary record and no count notice in any mode — exit 1 when the named check failed carries the verdict. The aggregate summary silence covers the summary notices only: each completed repair still writes its prose line to stderr in every mode [ORB-11597], and logged diagnostics may appear on stderr regardless of mode. By default, human aggregate doctor output prints only findings, one plain line per finding; `--all` prints the full table with rows ordered by severity: errors, warnings, ok, info, then skipped. `--problems` is accepted as a hidden compatibility alias for the default findings report. In terminal table mode (`--all`), doctor appends a separate findings section for every check that is neither ok nor info, with errors before warnings and then skipped; finding messages and `Fix:` actions wrap to the sink width. Whenever terminal-width fitting shortens cells or removes columns, the full-output hint names `--format plain` and `--json` and appears once on stderr after the table and any findings section. Uniform-value suppression in an otherwise fitting table does not trigger the hint. The hint is advisory: when stderr is closed it is dropped, and the command's exit status is unchanged [ORB-26711]. An all-ok table has no findings section, but still gets the hint if its cells were shortened or columns were removed to fit.

## 2. Column Widths

Widths are computed from the result set, never declared as literals.

1. Each column's natural width is the maximum display width of its header and its cells, measured in grapheme clusters, not bytes.
2. If the sum of natural widths plus gutters fits the sink width, use natural widths and stop.
3. Otherwise, shrink only columns marked *flexible*, largest first, until the total fits. Columns marked *fixed* (IDs, statuses, timestamps, durations) never shrink.
4. A flexible column has a floor of 8 display columns. If the total still does not fit with every flexible column at its floor, drop flexible columns from the right until it does, and note the dropped columns on stderr.
5. If the remaining columns still do not fit, drop columns explicitly marked optional from the right until they fit, naming each on stderr. Optional fixed cells remain whole when shown. Plain and JSON output retain all fields.
6. If the remaining columns still do not fit — an all-fixed layout wider than the sink, say — render every cell whole and note on stderr that the table is wider than the terminal and that `--format plain` or `--json` carries the full row. Fixed cells are never cut silently.

**Invariant:** the same result set rendered at two terminal widths differs only in truncation and column presence — never in row count, row order, or the value of a fixed column.

## 3. Alignment

- Text, IDs, names, paths: left.
- Counts, durations, sizes, percentages: **right**, so magnitudes compare vertically.
- A numeric column carries its unit in the header (`DURATION (ms)`), not repeated in every cell. `187` right-aligned under a unit header beats `187ms` left-aligned.
- Timestamps: left, fixed-width format, never localized. Use a single format across the CLI.

## 4. Truncation

- Overflow is truncated with a single `…` occupying one display column, never wrapped. `Row::max_height(1)` is not an option a call site may decline.
- Truncate the **middle** for values whose tail is identifying (paths, branch refs, hashes); truncate the **tail** for prose (descriptions, titles).
- **Truncation implies a detail path.** A list command that can truncate column *C* must have a documented command that prints *C* in full for one record. Adding a truncatable column without one is incomplete.
- Truncation never applies to `json`, `ndjson`, or the plain piped form. Those carry full values at any width.

**Failure mode this prevents:** silent loss. A value that is cut with no `…` and no way to recover it is indistinguishable from a value that was short.

## 5. Column Selection

- **Uniform-value suppression.** In the `table` rendering `auto` chooses for a terminal, a column whose value is identical across every row of the result set is not rendered. It stays present in `json`. This is what removes `BUILTIN` from an all-builtin `orbit tool list` without a per-command decision.
- Suppression is computed per invocation, so a filtered result set may show fewer columns than an unfiltered one. That is intended: the column carried no information *for this result set*.
- **The plain form is never suppressed.** It has no header by default, so a dropped column is invisible: every later field simply shifts one position left, and `cut -f4` silently reads a different field than it did for the previous result set. `orbit audit list --status denied` emitted three fields where a mixed-status listing emitted six, because the denied rows' timestamps agreed to the second [ORB-12113]. Suppression is a readability heuristic for a human reading columns; a pipe gets the table's full shape.
- `--format table` (explicit) disables suppression, so a caller who wants stable columns can ask for them.
- Never suppress a column the user filtered on — if `--status done` was passed, `STATUS` renders even though it is uniform.

## 6. Empty and Degenerate Results

- Zero records: print one line to **stderr** naming what was searched and, where cheap, why it may be empty (`no tasks matching --status done (12 tasks total)`). Print nothing to stdout. A consumer piping the command receives an empty stream, not prose.
- One record: still render the table. Do not switch to a key-value view — the shape must not depend on the count.
- A cell whose value is absent renders as `-` in `table` mode and `null` in `json`. Never an empty cell; an empty cell and a missing column are visually identical.

## 7. Migration

The path from current behavior:

1. ~~Change the preset in `crates/orbit-cli/src/output/common/table.rs` to a borderless one and switch `ContentArrangement` off full-width wrapping.~~ Done [ORB-10567].
2. ~~Make `add_single_line_row` (now `Table::add_row`) the only exported row constructor; convert the 19 call sites that use `Table::add_row` directly.~~ Done [ORB-10567] — `output::common::table::Table` wraps `comfy_table`, and its `add_row` is the only constructor reachable from a command module.
3. ~~Move width computation behind the sink (see [./output-modes.md](./output-modes.md) §1) so it is not resolved from a terminal that may not exist.~~ Done [ORB-10570] — `OutputSink` prefers `COLUMNS`, falls back to a terminal query, and resolves a zero width for non-terminal sinks; `Table::emit` consumes that resolved width when sizing columns.
4. ~~Convert `print_audit_event_line` and the `orbit audit list` view from hand-padded format strings to the table path.~~ Done [ORB-10570] — `audit_event_table` uses per-column sizing. Health/status text blocks no longer reach stdout in human modes (`orbit migrate`, `orbit doctor`, `orbit tool doctor`). Tool doctor and migration keep their non-record notices on stderr in every mode [ORB-21576]. The workspace doctor `--all` report keeps its human notices on stderr in table/plain modes, writes the failure count to stderr in JSON/NDJSON when checks fail, and ends its NDJSON stdout with the structured summary record while JSON stdout remains the check-row array; the default short findings report prints its count line on stdout with no stderr count or healthy notice, and a named `--check` instead returns one check object or record with no summary or count notice, exit 1 carrying a failed check's verdict. Healthy or warning-only aggregate summary notices add nothing to JSON/NDJSON stderr, but a completed repair's stderr line and any logged diagnostics still appear in every mode. Doctor repair counts are already fixed [ORB-11597]. The terminal findings section is the full-detail view added by [ORB-14829].
5. ~~Add per-column *fixed*/*flexible* and alignment metadata at each call site.~~ Done [ORB-10567] for the 21 table call sites, via `Column::fixed` / `Column::number` / `Column::path` / `Column::filtered`.

Step 3 uses the sink contract in [./output-modes.md](./output-modes.md) §1. Step 4 remains per-command and may proceed incrementally.

The piped form now follows §1: `auto` on a non-terminal sink selects plain output, which suppresses the header and carries full values separated by tabs without ANSI or truncation. `--format table` explicitly requests the header-bearing table; a non-terminal sink still has no width, so it does not truncate values.

No table-mode list snapshot existed to update: the checked-in output goldens capture piped forms, and no golden covers the terminal table form because it needs a terminal (see [../2_design.md §8](../2_design.md#8-test-coverage-of-output)). The migration therefore added fixtures instead: unit rendering assertions at pinned widths (since retired for boundary tests), and an end-to-end *N*-records-is-*N*-lines assertion for `orbit tool list` and `orbit task list` in `crates/orbit-cli/tests/output/table_rendering.rs`.

The single-record commands for truncatable columns, including diagnostic and parameter detail recovery [ORB-21575], are recorded in [../references/detail-commands.md](../references/detail-commands.md).

## Task References

- [ORB-10567] — Replace bordered wrapping tables with borderless one-line rows and column metadata.
- [ORB-10570] — Gate color and width at the sink, convert audit tables, and move errors to stderr.
- [ORB-11597] — Move doctor repair notices to stderr and include repair counts in structured result rows.
- [ORB-12113] — Keep plain-output columns stable rather than suppressing uniform values.
- [ORB-14829] — Show full workspace-doctor findings and remediation below its terminal table.
- [ORB-21575] — Add full detail recovery for audited truncated views.
- [ORB-21576] — Move non-record health/status trailers off stdout to stderr in every mode.
- [ORB-26711] — Drop the advisory terminal-table shortening hint instead of panicking when stderr is closed.
- [ORB-42188] — Escape terminal control characters in table, plain and stored-text views.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
