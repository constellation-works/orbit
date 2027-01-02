---
title: Terminal Interface — Design
owner: claude
created_date: 2026-08-01
updated_date: 2027-01-01
last_validated: 2026-12-19
status: Accepted
feature: terminal-interface
doc_role: design
type: design
summary: "Current orbit-cli output implementation — borderless single-line tables sized by the sink, one semantic color mapping gated in one place, errors on stderr — and where it still diverges from the specs."
tags: [terminal-interface]
paths: ["crates/orbit-cli/src/output/**", "crates/orbit-cli/src/command/**"]
related_features: [terminal-interface]
related_artifacts: []
---

# Terminal Interface — Design

This document describes what `orbit-cli` renders today. It is deliberately a record of the current implementation, not of the target: the target is prescribed by [./specs/](./specs/) and decided in [./4_decisions.md](./4_decisions.md). Where current behavior diverges from a spec, this doc says so and names the spec, so a reviewer can tell an intentional gap from a regression. Web dashboard rendering is out of scope and lives in [user-interface/2_design.md](../user-interface/2_design.md).

## 1. The Output Module

`crates/orbit-cli/src/output/` holds one file per top-level command whose output has its own rendering (`attention.rs`, `inventory.rs` for `orbit ps`, `notice.rs`), the `doctor/` directory (`mod.rs`, `finding.rs`, `payload.rs`, `repair.rs`, `report.rs`, `short.rs`) for `orbit doctor`, the `config/` directory (`mod.rs`, `crew.rs`, `json.rs`, `payload.rs`, `text.rs`) for `config show`, and `common/` for the modules every command shares. `common/table.rs` owns list rendering, `common/color.rs` maps domain values to roles, `common/payload.rs` carries records and their human view, `common/render.rs` projects that view into bytes, `common/json.rs` serializes payloads and error envelopes, `common/sink.rs` resolves the invocation's rendering answers, `common/wrap.rs` is the one display-width word-wrapping engine behind prose, `doctor`, `config show` and help wrapping, `common/record_actor.rs` reads a record's structured actor attribution, `common/timestamp.rs` formats the short UTC stamp human views print, and `common/pipe.rs` turns a closed stdout into a silent exit. Command bodies return payloads; `common/render.rs` is the shared renderer, while `common/table.rs` retains the layout policy (§2).

`common/payload.rs` is the normal-output contract and `common/render.rs` owns its projection. `common/json.rs` still owns `error_payload`, which projects an `OrbitError` into `{error, code}` plus optional `did_you_mean`, `artifact_origin`, and task-bundle corruption fields. Two caveats remain: `error_code` maps recognized variants explicitly and falls back to `OrbitError::wire_code()` for the rest, rather than using a literal `internal_error` catch-all; and a `RemoteTool` error starts from its remote payload. When a failed resident action key is available and that payload is an object, `error_payload` adds or replaces `action_key`; otherwise the remote payload is unchanged. Locally built error objects also include `action_key` when available. Consumers still cannot assume a remote payload has a `code` field.

## 2. Table Construction

`output/common/table.rs` owns a `Table` type that buffers rows and renders them itself; `comfy_table` is an implementation detail it never hands out. `Table::add_row` buffers cells; `Table::render_at` builds each `comfy_table::Row` with `max_height(1)`, keeping every rendered row to one line and making the unbounded path that made a row span three or four lines unreachable from a command module [ORB-10567]. Command source files that construct tables use either `build_table(&headers)` (all columns plain text) or `Table::new(vec![Column…])` when a column is an identifier, a number, or a path.

Rendering applies the `NOTHING` preset with `ContentArrangement::Disabled`, two-space right padding on every column but the last, and a dim header row. Widths are computed from the result set: natural widths first, then flexible columns shrink widest-first to a floor of 8, then flexible columns drop from the right with a notice on stderr. Fixed columns never move. Overflow truncates with `…` — tail truncation is `comfy_table`'s, middle truncation (`Column::path`) is applied before the grid sees the cell.

Two selection rules run before layout: a column whose value is identical in every row of a result set is suppressed in the table form unless the caller marked it `filtered` (the user filtered on it), the view opted out with `keep_all_columns`, or the table form was requested with `--format table`; `keep_when_uniform` preserves columns for other view-specific reasons. A filtered column stays visible and its cells render neutrally. A result set with no records prints its empty-state line to stderr, leaving stdout empty. Satisfies [./specs/table-rendering.md](./specs/table-rendering.md) §§1–6 [Borderless Tables With Truncate-to-Width Rows](./4_decisions.md#borderless-tables-with-truncate-to-width-rows). Width and styling are both read from the sink in `Table::emit` [ORB-10570], so a zero-width sink truncates nothing and a sink that disallows color renders the bytes a file would get. The plain form now suppresses the header and disables truncation, while [./references/detail-commands.md](./references/detail-commands.md) records which truncatable columns have detail commands and which views still lack one.

## 3. Line Output

The last hand-padded list is gone. `orbit audit list` used to print each event through `print_audit_event_line` in `command/audit/support.rs`, a single `println!` with the format string `"[{}] {:<8} {:<6} {}:{:<20} {}ms"` — literal widths that held only while every value fit, no header, and a left-aligned duration carrying its unit per row. It now builds a `Table` with computed widths, a header, a `filtered` flag per filterable column, and a right-aligned `DURATION (ms)` [ORB-10570]. Satisfies [./specs/table-rendering.md](./specs/table-rendering.md) §2 and §3.

Command modules return `CommandOutput`; record output is assembled in `Payload`s and projected by `output::common::render`. There are no direct `println!` calls under `command/`: `common/render.rs` and `common/table.rs` write the human projection, while command code may send progress and notices to stderr. `output::common::color` still builds colorized text blocks and stream data, with its `colored` backend policy set from the sink at startup.

The audit view still demonstrates the difference between the two renderings. [ORB-10228] added trusted session-context fields (`workspace_id`, `caller_machine_id`, `transport`, `mcp_call_id`) to `audit_event_to_json`; the human table does not expose those fields, while the shared payload keeps them available to JSON consumers.

## 4. One Color Vocabulary

`common/color.rs` holds a single `role_for(Domain, &str) -> Role` table covering task status, priority, task type, job state, doctor status, and audit status together, and two renderings of a tagged value: `cell(value, tag)` for a table row and `text(value, tag)` for a line. A `tag` is either a `Role` the call site names outright — `text("Workspace healthy.", Role::Ok)` — or the `Domain` the value came from, which the table resolves. Unmapped values are `Neutral`, never a panic.

The eight per-domain wrappers this replaced (`status_color`/`_cell`, `priority_color`/`_cell`, `job_state_color`/`_cell`, `doctor_status_color_cell`, `task_type_color_cell`) are gone, and with them the two-edit cost visible in the history — [T20260427-43] added a `friction` arm to two functions, [ORB-10202] removed it from two — and the `backlog` drift between the pair. Adding a status is now one line in one table. Satisfies [./specs/color-and-styling.md](./specs/color-and-styling.md) §1 [One Semantic Color Vocabulary, Gated at the Sink](./4_decisions.md#one-semantic-color-vocabulary-gated-at-the-sink).

**The §3 palette-depth gap is closed [ORB-13140].** `comfy_table` renders `Color::Green` through `crossterm` as `\e[38;5;10m`, a 256-color code. `Table::render_at` rewrites that form for the four role colors to the 16-color bright code `\e[92m`, while `colored` renders the same role as `\e[32m`. The spec asks for 16-color ANSI, which both backends now emit, so they still disagree about the *shade* (bright against normal), though no longer about *whether* to emit. Filtered columns stay visible and render neutrally; [ORB-21574] resolved the uniform-filter divergence from §3.

## 5. Sink Resolution

`output/common/sink.rs` is the shared resolver for `is_tty`, `width`, `color_allowed`, and output mode [ORB-10569]. CLI construction calls `OutputSink::from_process(env, None, false)` to get the width for help text in `entry/discover.rs::cli_command`; a plugin-tree reparse can construct another help-width sink. After parsing, `entry/run.rs` resolves a separate dispatch sink with the requested format and legacy JSON options. Both paths use the common resolver, but the help-width sink is not reused for dispatch. Terminal-state queries — `COLUMNS`, `TIOCGWINSZ`, `NO_COLOR`, `CLICOLOR_FORCE`, and `IsTerminal` — remain confined to this module, as enforced by `scripts/architecture/check-terminal-state-guard.sh`; `command/log/tail.rs` colorizes from the sink the renderer hands its stream, not from a check of its own [ORB-10570], [ORB-10586].

`entry::run` applies `sink.apply_color_policy()` to the dispatch sink (which overrides `colored`'s own detection process-wide); `entry/finish.rs` passes that sink to `output::common::render::emit` — the dispatch sink's consumer. There is no `OnceLock`: [ORB-10586] threaded the payload return through `ExecuteCore::execute`, which made the sink available as a renderer parameter, and removed the process-global `sink::install`/`sink::active` path. §9 records the remaining limitations.

Both backends are now told, never asked: `Table::render_at` calls `enforce_styling()` or `force_no_tty()` from `sink.color_allowed()`, and `colored` is overridden at startup. `NO_COLOR=1` on a terminal therefore produces byte-identical output to a redirect on both a table-rendering and a line-rendering command. Table width comes from `sink.truncate_width()`, so a zero-width sink truncates nothing. Diagnostic summary prose wraps to the same width through `OutputSink::wrap_prose`, which `Block::Prose` selects for summary blocks [ORB-21940]; piped and machine-readable forms stay unwrapped. Satisfies [./specs/output-modes.md](./specs/output-modes.md) §1 and [./specs/color-and-styling.md](./specs/color-and-styling.md) §2 [Terminal Output Is a Rendering of a Structured Payload](./4_decisions.md#terminal-output-is-a-rendering-of-a-structured-payload), [One Semantic Color Vocabulary, Gated at the Sink](./4_decisions.md#one-semantic-color-vocabulary-gated-at-the-sink).

**Mode now drives the success path too.** A command returns a payload — a JSON document plus the blocks of its human view — and `output::common::render::emit` projects it into `table`, plain, `json`, or `ndjson` [ORB-10586]. `--format` and `ORBIT_FORMAT` are live on every list and detail command, `auto` on a pipe produces the plain form, and `ndjson` streams one record per line with a flush per record. Satisfies [./specs/output-modes.md](./specs/output-modes.md) §2–§3. Some commands return `CommandOutput::Silent` because their effect is the output or they have no record stream: MCP `serve`/`listen`, `lease listen`, web `serve`/`connect`/`open`, host-prerequisites-only `init`, and pipeline-worker execution. `output::common::render::emit` produces no output for `Silent`; mutations with a success record, including task update and workspace init, return payloads and honor the resolved mode.

## 6. Per-Command Structured Output

`--json` is declared once in `entry/output_args.rs` and installed throughout the assembled command tree, including plugin-derived groups. It selects the sink's compatibility rung and preserves historical always-pretty JSON bytes. Command-local `--ops` flags retain their record-shape meaning and also select that rung. A plugin-derived `--json` tool-input flag keeps its own meaning; callers select output JSON before the verb or through `--format json` on that leaf. Commands build a `Payload` and the shared renderer chooses the human, JSON, or NDJSON projection.

The shared path keeps the JSON document and human view together. `orbit tool list` still derives a human `REQUIRED INPUT` summary from the parameter data, but it is rendered from the same collected records as the JSON document. The global `--format json|ndjson` modes are available alongside the shorthand; NDJSON emits one complete record per line. The remaining compatibility exceptions are documented in §§7 and 9.

A global `--format auto|table|plain|json|ndjson` is accepted on every command that does not already own a `--format`. `plain` selects the untruncated piped form on any sink. `audit export` keeps its file-serialization option, independently of the sink's output mode. `entry/output_args.rs` extracts the deepest global value and rejects `--json` combined with a conflicting non-JSON output format, with exit 2 and a JSON usage error on stderr. It resolves the mode once with the sink, and `output::common::render::emit` consumes it for successful payloads. Both JSON spellings also select machine-readable errors on stderr.

## 7. Empty States and Errors

Table-backed empty results print their configured empty-state line to stderr and leave stdout empty; for example, `orbit run history` uses `no runs recorded`. Task artifact reads go through `command/task/artifact.rs`, which returns a payload like every other command; no separate legacy path prints its own sentence.

Errors are routed through `entry/finish.rs::print_error`, which emits the JSON error payload when the command declared a JSON preference *or* the sink resolved a JSON mode, and a plain message otherwise. **Both go to stderr, in every mode** [ORB-10570]. This is a breaking change for any script that parsed the error object off stdout; the exit code (`1`, or `2` for a clap usage error) was already the reliable signal and is unchanged.

A closed stdout is not an error. During rendering, `output/common/pipe.rs` suppresses the `failed printing to stdout: … (os error 32)` panic report and catches its unwind as a successful rendering outcome, so the command audit can finalize before exit. Outside that boundary its panic hook exits 0 silently. `log` maps a `BrokenPipe` write error to `Ok`. `orbit audit list --limit 20000 | head -1` (2.5 MB, well past the pipe buffer) exits 0 with empty stderr. Satisfies [./specs/output-modes.md](./specs/output-modes.md) §5.

## 8. Test Coverage of Output

Each argument is one line of help: the flag, what it does, its default and its values, at most 100 columns. `help::install_option_rows` renders the `Arguments:` and `Options:` sections and has each command's template print them, because Clap's `--help` puts the text below the flag; `-h` and `--help` therefore print the same rows. The sections are stored as the command's `author` rather than as template text, so braces in help print as written; on the root command, `help::root_help_template` returns the `Plugins:` grouped rows separately and `help::install_option_rows` stores them in that same `command.author` channel ahead of `Options:` so literal braces in plugin manifest descriptions are not parsed as template tags. Texts share the column where most rows fit, and a row that would pass 100 columns there starts right after its flag. Values that do not fit the line, or that have help of their own, stand once under a `--flag values:` heading the line names. `help_row::every_option_shares_one_line_with_its_text` checks every page. The detail behind a line is in the orbit skill's `references/cli-options-*.md`. On a terminal narrower than the line, the text wraps under itself, or goes below the flag when fewer than 16 columns are left [ORB-41690].

Clap-rendered help (about text, command lists, footers) wraps to the sink width with a hanging indent: the workspace enables Clap's `wrap_help`, `cli_command` hands Clap the sink width, and `help::hang_wrap_footers` wraps footer lines first so a continuation stays under its example. A block of contiguous indented lines whose rows all fit the sink width keeps its original layout, aligned columns included [ORB-24289]. Once any row in the block overflows, a footer's aligned example column holds while it leaves at least 24 columns for the explanation; below that, every aligned explanation in the block stacks under its command, so no explanation wraps a word per line [ORB-24274]. The built-in hand-built grouped rows remain template text Clap never re-wraps, while the root `Plugins:` grouped rows travel through `{author}` (which Clap's `write_author` passes through `textwrap::wrap(author, self.term_w)` rather than emitting as raw template text). Piped help has width 0, which keeps source formatting and so stays unwrapped; the goldens pin that form. The PTY test `clap_help_wraps_to_the_terminal_width_with_a_hanging_indent` covers the terminal layout at 60, 80 and 120 columns [ORB-20753].

Checked-in output goldens under `crates/orbit-cli/tests/output_goldens/` cover the plain and JSON forms of tool and task lists; they also cover a plain task detail view and the layer provenance of `config show --json`. CLI long-help goldens live under `crates/orbit-cli/tests/help_goldens/` and are compared against the binary's `--help`. `tests/snapshots/` holds the MCP tool listing. The list-command integration goldens capture piped output; ordinary terminal table layout and doctor findings are exercised by the boundary fixtures in `crates/orbit-cli/tests/output/table_rendering.rs` and `crates/orbit-cli/tests/output/doctor.rs`. The full findings behavior landed in [ORB-14829].

The first rendering assertions arrived with the borderless migration [ORB-10567]. `crates/orbit-cli/tests/output/table_rendering.rs` runs the binary and asserts that an *N*-record `orbit task list` is *N* body lines under one header with no box glyphs, and that a zero-result list leaves stdout empty. A PTY regression also confirms filtered task status and priority values render neutrally while unfiltered semantic values retain their roles.

`crates/orbit-cli/tests/output/table_rendering.rs` also runs a piped table with `COLUMNS=200` and `CLICOLOR_FORCE=1`, asserting that the long title survives without width adaptation or ANSI styling [ORB-10570]. The built binary resolves its real non-terminal sink, so the assertion covers rendering as well as sink selection.

Built-binary tests cover the global JSON shorthand at every command level, conflicting output options, plugin input compatibility, and preservation of the local audit export format. An exhaustive assembled-tree parser test also covers hidden leaves that help output cannot enumerate.

## 9. Concerns & Honest Limitations

**The specs and implementation share the main rendering path.** Full detail recovery for the audited truncated views is complete [ORB-21575]. Tool doctor and migration inspection send their non-record health/status notices to stderr in every mode [ORB-21576]. Workspace doctor's summary notices are scoped to the aggregate report: its count and healthy lines stay on stderr in table and plain modes, a failing aggregate run also sends the count to stderr in JSON and NDJSON, and a healthy or warning-only aggregate run adds no summary output to JSON/NDJSON stderr. Only that aggregate report's JSON is the check-row array, with NDJSON appending the structured summary record after the rows. A named check (`--check <name>`) instead returns one check object in JSON or one record in NDJSON, with no summary record or count notice in any mode; exit 1 when that check failed carries the verdict. The aggregate summary silence covers those notices only: each completed repair still writes its prose line to stderr in every mode [ORB-11597], and logged diagnostics can appear on stderr regardless of mode. The explicit `Silent` compatibility cases and differing basic-palette shades remain as described above. The shared fitter warns on all-fixed overflow without cutting identifiers [ORB-20485].

**The payload refactor was broad.** `ExecuteCore::execute` now returns `CommandOut` (`Result<CommandOutput, OrbitError>`), and `entry/finish.rs` hands the result to `output::common::render`. `CommandOutput::Silent` remains for no-record operations such as MCP and web servers, host-prerequisites-only init, and pipeline-worker execution; the renderer emits nothing for that variant. Task update and workspace init return `Payload::detail`, so their human confirmation text and JSON document are projections of the same payload rather than a separate printing path.

**Terminal width detection needed no new dependency.** The sink asks `TIOCGWINSZ` through the `libc` dependency `orbit-cli` already carries on unix, after `COLUMNS`. Non-unix has no query and falls back to `COLUMNS` alone. `comfy-table` no longer resolves width for the tables it draws — `Table::render_at` passes an absolute constraint per column — so the 0 fallback ("do not truncate") reaches a real consumer and is asserted against one.

**The role vocabulary is lossy on purpose and may be wrong.** Collapsing `in-progress` into `active` and `review` into `neutral` discards distinctions operators may be reading today. No one has checked whether the current colors are load-bearing in practice.

**Accessibility is unaudited.** The palette has never had a contrast check against common terminal themes, and the specs' "color is never the sole carrier" rule is asserted, not verified.

**Little is enforced.** `scripts/architecture/check-terminal-state-guard.sh` rejects a new terminal-state query outside the sink, and `Table::render_at` caps each rendered row at one line with `Row::max_height(1)`. Nothing rejects a new `comfy_table::Table` in a command body, direct tabular printing that bypasses payload rendering, or a `colored` call that bypasses `output::common::color` — the last is currently harmless only because the process-wide override catches it.

**The sink is no longer a process global.** [ORB-10586] changed command execution (`ExecuteCore::execute`) to return a payload, which gave the renderer a call site to take the sink as a parameter; `sink::install`/`sink::active` are deleted and two in-process invocations can render against different sinks. [The Output Sink Is a Process Global, Not a Renderer Parameter](./4_decisions.md#the-output-sink-is-a-process-global-not-a-renderer-parameter) recorded the global as the decision and is superseded by that change, not amended by it — its reasoning (command execution took no renderer argument) stopped being true rather than being outweighed.

**Mutation results use the payload renderer.** `task update` and `workspace init` return `Payload::detail` with a JSON document and a human text block. The shared renderer emits the document for `--format json` and `--format ndjson`, and the text block for table and plain modes; these commands do not print their success prose directly or return `Silent`. Other no-record operations may return `CommandOutput::Silent`; `output::common::render::emit` ignores that variant, so a format flag cannot create a JSON document where the command has no records.

**Nothing rejects a new `Silent` command that prints records.** The trait makes returning a payload the obvious thing to do, but a command that builds a table and prints it itself would still compile — `Table::emit` is `pub(crate)`, so it is reachable from `command/`.

## Task References

- [ORB-10202] — removed the `friction` arm from both halves when the status was retired.
- [ORB-10228] — added trusted MCP session context to the audit event JSON payload, but not to the printed line.
- [ORB-10356] — Make OrbitError non-exhaustive and add the internal-error JSON catch-all.
- [ORB-10567] — Replace bordered wrapping tables with borderless one-line rows and column metadata.
- [ORB-10569] — Introduce the output sink and global format selection.
- [ORB-10570] — Gate color and width at the sink, convert audit tables, and move errors to stderr.
- [ORB-10586] — Convert command bodies to payload returns and give the shared renderer stdout ownership.
- [ORB-11597] — Move doctor repair notices to stderr and include repair counts in structured result rows.
- [ORB-13140] — Translate table role colors to basic 16-color ANSI after layout.
- [ORB-14829] — Show full workspace-doctor findings and remediation below its terminal table.
- [ORB-20485] — Warn when fixed table columns exceed terminal width without cutting identifiers.
- [ORB-20753] — Wrap CLI help to the detected terminal width with hanging indents.
- [ORB-21574] — Make filtered table cells neutral while keeping their columns visible.
- [ORB-21575] — Add full detail recovery for audited truncated views.
- [ORB-21576] — Move non-record health/status trailers to stderr in every mode.
- [ORB-21940] — Wrap diagnostic summary prose to the terminal width.
- [ORB-24274] — Stack narrow help-footer explanations under their command when the shared column leaves fewer than 24 columns.
- [ORB-24289] — Qualify the help-footer stacking rule with its all-rows-fit exception.
- [ORB-40002] — Correct §1's output-module file list (`config/` directory, `inventory.rs`, `common/record_actor.rs`, `common/timestamp.rs`).
- [ORB-41690] — Switch narrow-terminal option-row stacking from `MIN_EXPLANATION_WIDTH` (24) to `MIN_OPTION_HELP_WIDTH` (16 columns).
- [T20260427-43] — Extend the earlier duplicated color vocabulary for friction status.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
