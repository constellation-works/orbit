---
type: design
summary: "Spec: Output Modes and Sink Resolution"
last_validated: 2026-12-24
created_date: 2026-08-01
---

# Spec: Output Modes and Sink Resolution

Every `orbit` command produces a structured payload and hands it to a renderer. The renderer resolves one output mode — `auto`, `table`, `plain`, `json`, or `ndjson` — from global flags, environment, and the properties of the sink, once per invocation. A command body never decides how it is displayed, never asks whether stdout is a terminal, and never writes to stdout directly.

## Why This Exists

Before the migration, structured output was a per-command opt-in on 86 of 150 argument structs, hand-written alongside the human rendering in the same function, and the two drifted. Nothing detected whether stdout was a terminal, so a pipe received box-drawing characters and ANSI escapes. Both followed from rendering decisions living in command bodies. Rationale in [Terminal Output Is a Rendering of a Structured Payload](../4_decisions.md#terminal-output-is-a-rendering-of-a-structured-payload).

## 1. The Sink

The sink is resolved once at startup and answers every environment question. Nothing downstream may re-derive these.

| Property | Source | Fallback |
|----------|--------|----------|
| `is_tty` | `IsTerminal` on stdout | `false` |
| `width` | `COLUMNS` env, else terminal query | `0` (means: do not truncate) |
| `color_allowed` | see [./color-and-styling.md](./color-and-styling.md) §2 | `false` |

**Invariant:** `is_tty == false` implies `width == 0` and `color_allowed == false`. A non-terminal sink is never width-adapted or styled, regardless of what `COLUMNS` says.

`width == 0` disables truncation rather than assuming 80. Assuming a width for a sink that has none produces silently truncated data in a file, which is worse than a long line.

Prose blocks word-wrap to this width in terminal `table` mode: diagnostic summary prose; the `orbit task show` record and `--fields` text; `orbit routine show` and `orbit auto-task show`; and table notices. Explicit line breaks are preserved. Continuations align with the text after a `- ` bullet, a short `Label: ` prefix or a leading timestamp such as `[04:03] ` (history and comment rows); other lines retain their leading indent. A `Label: ` counts as a label only when `Label:` (colon included) is at most 32 display columns, at most three words, and contains no parentheses; a colon in a longer or parenthesized opening is sentence punctuation, so the line wraps at its own indent. If the indent would split a token, the whole line wraps without hanging indentation. The wrapper uses display columns and breaks between words; a token wider than an entire line is split to fit.

`config show` carries each row's trailing-prose column alongside its text [ORB-23503], so
values and tags containing spaces retain their padded cells when descriptions
wrap. Continuations align with the description column when it leaves at least
24 columns; narrower terminals use a shallow hanging indent. When even the
cells do not fit, the whole row wraps. Plain output keeps the complete rows.

Verbatim text blocks and table rows retain their existing layout. Pipes, explicit `plain`, and machine-readable modes retain unwrapped prose and notice bytes.

## 2. Mode Resolution

Precedence, first match wins:

1. `--format <mode>` explicitly passed.
2. `--json` (global shorthand), or a command-local `--ops` → `json`.
3. `ORBIT_FORMAT` environment variable.
4. `auto`.

`auto` resolves to `table` when `is_tty`, and to the **plain** form otherwise. Plain is `table` with the header suppressed, borders and ANSI absent, truncation disabled, and single-tab field separators — the form `cut -f` expects. `--format plain` explicitly selects this form on any sink, with the same bytes as the default piped rendering. The global `--header` asks the plain form to start each table with its header row, tab-separated and escaped like the fields beneath it, so a reader over ssh or a pipe can tell the columns apart. It is opt-in: without it the plain form keeps exactly the bytes above, and it has no effect in `table` mode, which always carries a header, or in `json` and `ndjson`.

`--format`, `--json` and `--header` are each declared once and installed across the assembled command tree, including plugin-derived groups. They are accepted at the root and after subcommands, and appear in help. Subcommand help lists inherited options as single-line entries under **Global options**, pointing to `orbit --help` for their one-line texts and the output format values. Command-owned flags retain their own help. `--json` selects JSON through the existing compatibility rung, preserving its always-pretty output. Combining it with an explicit non-JSON output `--format` is a usage error (exit 2), reported as JSON on stderr. `--json --format json` is accepted. Command-local `--format` arguments keep their own meaning: `audit export --format json|csv` selects the exported file's serialization; `--json` independently selects the sink's output mode; the existing file export and human confirmation remain unchanged. There are no built-in command exclusions. A plugin schema may derive a `--json` tool-input flag with a different meaning; that flag is preserved. Select output JSON at the root/group (for example `orbit --json plugin-ns verb --json`), or use `--format json` on that leaf.

## 3. Mode Contracts

| Mode | Shape | Truncates | Color | Streams |
|------|-------|-----------|-------|---------|
| `table` | aligned columns, header | yes, to `width` | if allowed | no |
| plain | tab-separated, no header unless `--header` | no | no | no |
| `json` | one document | no | no | no |
| `ndjson` | one document per line | no | no | **yes** |

- `json` for a list command emits a single array or its documented envelope; for a detail command, a single object. For example, `orbit run history --json` retains `{"runs":[...]}` (including with `--incidents`), and `--failures --json` uses `{"failures":[...]}`. `--format json` is pretty-printed only when `is_tty`; `--json` keeps its historical pretty form (see Migration). Commands with no table or plain view preserve pretty JSON in those human modes.
- `ndjson` emits one complete JSON value per line and flushes per record. Row-only list commands emit their rows in listing order without a document envelope; an empty row-only list emits no records. This includes ordinary, incident and failure rows from `orbit run history`. `orbit attention` is an envelope-style exception: its NDJSON records contain each item followed by a `{"summary":...}` record for counts, cursor and degradation metadata (plus `acknowledged` or `wait` when present), even when there are zero items. `orbit notice list` and `orbit ps` follow the row-only rule [ORB-33463]: before it, `--format ndjson` printed one `{notices, degraded}` or `{complete, processes, reasons}` envelope line, which is a **breaking change** for a script that indexed `.notices` or `.processes`. `--json` still prints the envelope: for `orbit notice list` it is `{notices, degraded, total, truncated}`, where `total` is `null` while a home is degraded. The NDJSON form of `orbit notice list` carries only the notice objects, so `degraded`, `total` and `truncated` appear only in the envelope. Each of them that applies is also written to stderr in every mode as a trailing line: `not read: <homes>` for `degraded`, and for `truncated` `notices truncated (showing N of M); raise --limit (max 200) or filter with --status, --kind, --scope, --link, --author-class or --host` below the 200-notice cap, or `notices truncated (showing 200 of M, max 200); filter with --status, --kind, --scope, --link, --author-class or --host` at the cap with no `--limit` hint (`showing N` omits `of M` when `total` is null) [ORB-33479]. List commands assemble their record payload before rendering, so records flush incrementally only after collection. Command-specific stream payloads such as `orbit log` emit as data arrives using their selected line format.
- The row-only lists below also print records in NDJSON, and emit nothing when there are no rows [ORB-40408]. Each printed its whole document as one line before, which is a **breaking change** for a script that indexed that envelope; `--json` still prints it.

  | Command | NDJSON records, in order | Also on stderr |
  |---------|--------------------------|----------------|
  | `orbit routine list` | `routines`, `retired`, `owner_only` | load errors; why a row is retired, inactive or owner-only |
  | `orbit task eligible` | `tasks`, then `conflicting` with `--explain` (those carry `conflicts`) | truncation |
  | `orbit search` | `results` | `notes`, including friction truncation and skipped workspaces |
  | `orbit run settlements` | `settlements` | |
  | `orbit run profiles` (without `--accuracy`) | `profiles` | |
  | `orbit run events` | `events` | |
  | `orbit decision list` | `requests` | truncation; `warnings` for unreadable requests |
  | `orbit experiment list` | `experiments` | |
  | `orbit agent ci-failures` | `records` | the window and class counts; `unreadable_tasks` |
  | `orbit resident list` | `mandates`, then each seat no mandate record covers, including every `fill_failed` seat | |
  | `orbit task locks list` | `by_task`, then `by_reservation` (those carry `reservation_id`) | |
  | `orbit tool list --role` | `tools` | |

  The other envelope fields (counts, totals, `built_at`, the role's surface size) appear only in `--json`. For `orbit decision list`, the truncation and warning lines are on stderr in every mode, `table` and plain included.
- The aggregate workspace `orbit doctor` report (no `--check`) keeps its JSON list as a bare array, where `status: "error"` and `status: "warning"` rows give the failure and warning counts. Its NDJSON output appends one summary record after the check rows: `{"summary":{"failures":N,"warnings":N,"text":"..."}}`. A named check (`--check <name>`) instead returns one check object in JSON or one record in NDJSON, with no summary record and no count notice in any mode; exit 1 when that check failed (0 otherwise) carries the verdict. Stderr placement of the aggregate report's summary notices and per-repair lines follows [table-rendering.md §1](./table-rendering.md).
- `table` and `json` for the same invocation describe the same records. The table may omit fields and reformat values; it may not contain a value absent from the payload, and it may not omit a record the payload includes.

## 4. Payload Rules

- A payload is serializable and self-describing. Field names are `snake_case` and stable — renaming one is a breaking change to the CLI's contract, on the same footing as renaming a flag.
- Absent values are `null`, not omitted, so a consumer indexing by key does not have to distinguish "missing" from "not applicable".
- Timestamps are RFC 3339 with an explicit offset. Durations are integers in a unit named by the field (`duration_ms`), never pre-formatted strings.
- Values are typed as they mean: a count is a number, not a string. Formatting a number for display is the renderer's job.
- Enum-like values (status, state, role) are the canonical lowercase token. Display casing is applied at render time.

## 5. Streams

- **stdout carries the payload and nothing else.** Warnings, counts, empty-state prose, and diagnostics go to stderr in every mode. Progress follows §6. A notice whose text is already in the structured document is written to stderr in `table` and `plain` modes; a mode that emits that document does not duplicate it on stderr [ORB-26684]. `ndjson` for a list emits records instead of the document, so it writes the notice to stderr too [ORB-40408]. The notes on `orbit search` use this exception.
- **Human output escapes stored text.** Detail views escape control characters as lists do: control, bidirectional and invisible formatting characters print as visible escapes such as `\u{1b}`. Line breaks and tabs in detail text stay, as does Orbit's own styling. The content of a stored file is written byte for byte to a pipe or file and escaped on a terminal. `json` and `ndjson` carry stored text unchanged.
- **A request that stops partway keeps its records.** `orbit run task-pilot` that fails after submitting a run writes the submitted runs to stdout as its payload, then reports the error on stderr as below, and exits `1`.
- **Errors go to stderr.** In `json`/`ndjson` modes an error is a single JSON object on stderr using the existing `error_payload` shape (`error`, `code`, and the optional `did_you_mean` / `artifact_origin` / task-bundle fields, plus `audit_warning` when the invocation's own audit row could not be written); in other modes it is a plain message. Implemented in [ORB-10570]; the payload previously went to stdout, which is a **breaking change** for a script that parsed it there. A retired workspace name's forwarding warning therefore waits in `json`/`ndjson` until a command succeeds, and a failed command drops it. A followed stream (`orbit run logs --follow`, `orbit log -f`) is the exception: it runs until it is stopped, so it writes the warning once its input has opened, and a failure after that leaves the warning on stderr ahead of the error object. `table` and `plain` write it as soon as the name resolves [ORB-40993]. Tracing stderr diagnostics follow the same hold-until-ready rule in machine modes (including `orbit tool run` and plugin commands whose errors are JSON) unless `RUST_LOG` is explicitly set: any installed JSONL log feed receives every event immediately, a succeeding command releases held warnings to stderr, and a refusal discards them before writing the JSON error object [ORB-41425]. Processes whose host owns the feed — commands running beside a run's broker (`ORBIT_PLUGIN_BROKER` set without an explicit `--root`/`ORBIT_ROOT` diverting the feed) and children below a confined plugin backend — install no local JSONL layer so they never open a log file. Because stderr is their only layer and must remain one JSON object on machine-mode refusal (STD-01 R19), their held warnings are dropped with no local log copy on refusal, as well as on a panic while held, an early exit on closed stdout, or held output past the 256 KiB buffer cap; setting an explicit valid `RUST_LOG` bypasses the hold [ORB-41620].
- **Missing values name a recovery listing.** Missing tasks, runs, jobs, tools and workspace selectors point to their listing command. Omitting the run ID on an empty workspace reports that no runs exist. Only the `request_not_found` decision refusal omits the machine-code prefix from its plain message; other decision refusals include the prefix. JSON errors keep the stable `code` field. Explicit, more specific guidance takes precedence over a generic listing. Task and run recovery uses the caller's syntax: the CLI names `orbit task list` and `orbit run history` (or `orbit task show <id> --fields delivery` when a task ID was passed); MCP names `orbit_task_list` and `orbit_run {"action":"list"}` (or `orbit_task_show {"id":"<id>","field":"delivery"}`). When a task has no delivery run, the remedy reads the task without a projection: `orbit task show <id>` on the CLI or `orbit_task_show {"id":"<id>"}` over MCP [ORB-25809].
- **Usage errors follow the same rule.** An argv clap rejects is reported before any matches exist, so the mode is resolved from argv lexically: the last `--format <mode>` / `--format=<mode>` whose value is a mode (rung 1), any `--json`/`--ops` token (rung 2), then `ORBIT_FORMAT` and the sink as usual; nothing after a bare `--` counts. In `json`/`ndjson` the error is `{"error": <clap's message>, "code": "usage_error"}` on stderr. A `--format` value that is not a mode — the invalid value being reported, or `audit export`'s own `--format csv` — is not a request, so it falls through to `ORBIT_FORMAT`. Help and version output, including the help clap prints in place of a missing subcommand, are never rewritten.
- **Exit codes are load-bearing.** `0` success, `1` command failure (a missing record included — a missing task and a missing friction record are both `*_not_found`), `2` usage error. A command that printed an error object must not exit `0`.
- **A broken pipe is not an error.** `EPIPE` on stdout exits `0` silently — `orbit task list | head` must not print a panic.

## 6. Progress

- Spinners, progress bars, and status tickers are emitted only when `is_tty` and only to stderr.
- Progress output is erased before the process exits; a redirected stderr must not accumulate carriage-return frames.
- No progress in `json` or `ndjson`, even on a TTY. Those modes are chosen by consumers who are not watching.

## 7. Migration

1. ~~Introduce the sink and the global `--format`; leave every command body untouched.~~ Done [ORB-10569].
2. ~~Route the existing per-command `--json` branches through the resolver so precedence is centralized.~~ Done [ORB-10586]. That routing now reads the global `--json` and command-local `--ops` booleans from parsed matches at any level — the same walk `--format` uses — and passes them as `OutputSink::resolve`'s `legacy_json` rung. The individual output-only `json` fields are removed.
3. ~~Convert command bodies to return payloads.~~ Done [ORB-10586] for the command execution (`ExecuteCore`) signature; follow-up [ORB-11596] converted remaining record-output bodies that still forked on a command-local `--json` and wrote with `println!` / `CommandOutput::Silent`, so `--format json|ndjson` now projects those records through `output::common::render::emit`. Streams (`orbit log`) keep writing as they arrive and select JSONL vs the four-column view from `sink.mode()`, not from the local flag. [ORB-11622] converted `orbit workspace init` onto the same payload path. Doctor repair counts are also complete: [ORB-11597] moved the notices to stderr and added structured result rows. Non-record health/status trailers are also complete: [ORB-21576] moved the tool-doctor and migration notices to stderr in every mode. The workspace doctor aggregate report's summary notices are the scoped case (§3): shown on stderr in human modes, in JSON/NDJSON only as the failure count when a check fails, with each completed repair's own stderr line in every mode; a named `--check` has no summary notice at all. `workspace remove` returns a detail payload containing `workspace`, `id`, `removed: true`, and `left_task_store`. When a task-store partition remains, `left_task_store` contains its full `path` and `task_bundles` count, including zero for an empty partition. An unreadable partition has a null count. When there is no retained partition, `left_task_store` is null and the human view simply confirms removal. When a partition remains, the human view names its path and gives cleanup guidance for when the records are no longer needed.
4. ~~Once a command returns a payload, delete its inline table construction and let the renderer own it.~~ Done for every list and detail command [ORB-10586]. A command builds a `Table` and hands it back inside the payload; `Table::print` is gone, and `Table::emit` is called only by the renderer.
5. ~~Move error output to stderr and audit exit codes.~~ Done [ORB-10570].

Steps 1 and 5 landed out of order deliberately: gating color and width at the sink (step 1's payoff) and moving errors off stdout (step 5) are both independent of the payload conversion, and holding them behind a 154-impl signature change would have left `NO_COLOR` broken for the duration.

Step 5 is the only user-visible break for existing scripts (an error object moves from stdout to stderr). It is recorded against [ORB-10570] for the release drafter; per `RELEASING.md` step 2, `CHANGELOG.md` is compiled at release time rather than accumulated per-PR, so the entry is written there, not here. Do not ship it quietly.

Steps 2–4 shipped together in [ORB-10586] and change three things for existing callers, none of them the bytes of a successful `--json` invocation (verified by diffing the pre-change binary against the new one across 20 commands):

- The **default piped form** of a list command is now plain — no header, tab-separated — where it used to be the header-bearing table. That is §2's contract finally taking effect; `--format table` asks for the old shape from a pipe.
- An explicit **`--format` initially outranked `--json`** (rungs 1 and 2). The global shorthand now rejects contradictory combinations such as `orbit task list --json --format table`, with exit 2 and a JSON usage error on stderr. `--ops` retains its original precedence behavior.
- A **failing `--json` command reports its error as JSON on stderr**, because `--json` resolves the mode and §5 makes json-mode errors machine-readable. stdout is unaffected and still carries nothing on failure.

One deliberate deviation from §3, recorded here because it is a deviation: `--json` pretty-prints in every sink, while `--format json` pretty-prints only for a terminal. Every branch `--json` replaced called `print_pretty` unconditionally, and byte-identity for those invocations is an [Terminal Output Is a Rendering of a Structured Payload](../4_decisions.md#terminal-output-is-a-rendering-of-a-structured-payload) requirement, so the legacy rung keeps the bytes it had.

The global shorthand replaces the redundant per-command fields and the registry-level switch that declared them. Streaming commands (`log`, `run logs --follow`) retain their JSONL behavior; their internal rendering booleans are derived from the sink, not parsed as separate flags.

## Task References

- [ORB-10569] — Introduce the output sink and global format selection.
- [ORB-10570] — Gate color and width at the sink, convert audit tables, and move errors to stderr.
- [ORB-10586] — Convert command bodies to payload returns and give the shared renderer stdout ownership.
- [ORB-11596] — Convert remaining record-output commands onto shared payload rendering.
- [ORB-11597] — Move doctor repair notices to stderr and include repair counts in structured result rows.
- [ORB-11622] — Convert workspace initialization to shared payload rendering.
- [ORB-21576] — Move non-record health/status trailers off stdout to stderr in every mode.
- [ORB-23503] — Fit `orbit config show` text output to the terminal width while keeping padded cells.
- [ORB-25809] — Keep run-not-found recovery remedies from passing a missing run ID as a task ID.
- [ORB-26684] — Restrict terminal-only notices already present in the JSON/NDJSON document to `table` and `plain` stderr.
- [ORB-40408] — Emit one NDJSON record per row for the remaining enveloped lists.
- [ORB-41425] — Hold stderr tracing diagnostics in machine modes until ready so refusals stay one JSON object.
- [ORB-41620] — Document that stderr-only host-owned-feed processes drop held warnings with no log copy on machine-mode refusal.
- [ORB-42261] — Escape terminal control characters in detail views.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
