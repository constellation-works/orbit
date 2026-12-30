# Search

## Contents

- [Decisions](#decisions)

`orbit search` and `orbit.search` retrieve tasks, frictions and earlier decision
requests using lexical matching. For source callers, symbols, and implementations, read repository
files or use `rg`. Include the returned workspace selector when calling
task tools.

```bash
orbit search "scheduler retry" --kind task --limit 5
orbit search "scheduler" --tag perf --kind all
orbit search "recovery" --all
orbit tool run orbit.search --input '{"query":"scheduler retry","kind":"task","limit":5,"workspace":"<workspace-id>"}'
```

For `orbit.search`, pass only declared input parameters. `query` is the search
text parameter; `q` is not accepted. An undeclared key is refused with an
`invalid_input` error, which includes a did-you-mean hint when a close parameter
name is available. To verify this behavior, call `orbit.search` with an
undeclared key and check for the `invalid_input` error and hint.

Task search ranks indexed title, description, acceptance criteria, plan, and
execution summary chunks with SQLite FTS5 BM25. Query words need not be adjacent:
`"scheduler retry"` ranks chunks containing both terms first. When fewer than
`limit` full matches survive filtering, any-term matches fill the remaining
slots, ordered by matched-term count in the best chunk, then BM25. This any-term
pass accepts at most 32,000 words; a longer query that needs it is refused with
an `invalid_input` error.

These hits
carry `matched_by: ["partial", "terms:1/2"]`, also shown in the CLI MATCH column.
The `terms:n/m` label counts query terms in the best matching chunk.
Terms are quoted literally before FTS parsing. Prefer a few distinctive terms from
the task; search does not infer synonyms.

Task writes normally refresh search after releasing task and admission locks.
If the search shard or SQLite stays busy, the task is saved but results can
lag. Orbit marks the task for retry by the owner's scheduled sweep. Without
an active sweep, run `orbit search reindex` to refresh results. A rebuild
leaves repair marks in place until a later write or sweep refreshes the task.
Deletion retracts the task's chunks and coverage.

Comments, external references, and artifact manifest paths are indexed as
chunks too, so BM25 ranks them like the other indexed fields: their query
words need not be adjacent either. A substring supplement over the index
also supplements BM25 for every indexed field, including for queries inside
a token.

That supplement is a literal contiguous substring match: it is
case-insensitive with Unicode case folding, and it preserves the field's
raw whitespace, so a multi-word substring query matches only where the
words appear contiguously with the same internal whitespace. Tasks not yet
indexed with those sidecar fields still fall back to a bundle-document matcher
with the same substring semantics.

With no usable lexical index, or a status
selection the generated index cannot answer, that matcher supplements every
task instead. An `orbit search reindex` after upgrade indexes every task with
those fields. Artifact payloads are not searched. Frictions match a single
case-insensitive substring, so query words must be adjacent.

An empty multi-word result, or one with partial task hits, carries one short
note naming the next step. When a default search (no `--status`) returns
nothing and the same request widened to every status would return a match at
the same `limit` and `offset`, `notes` also says which default status filter
hid it and points to `--all` (CLI) or `all: true` (MCP/tool). An empty
multi-word search can therefore carry both notes: retry with `--all` first. The
rules in this file are the full semantics.

Before creating a task, search its distinctive title or description terms to
check for duplicates. Use the same query form for prior context after loading a
task. When useful results appear, inspect them before trying another query.

Results retain `mode: "lexical"`, `kind`, `notes`, and `results`. Read the task
record to judge relevance. `--kind` accepts `task`, `friction`, `decision`, or `all`.
Repeated `--tag` values use AND. `--status` takes `kind:value` tokens, such as
`task:open`; explicit statuses override `--all` for that kind.

`--exclude-tag` / `exclude_tag` (repeatable list) drops every task or friction
hit carrying any listed tag, ignoring case:

- `auto-task:*` (a trailing `:*`) drops the whole namespace, so
  `exclude_tag: ["auto-task:*"]` removes every auto-task-minted task.
- Any other entry drops only that exact tag: `design` keeps `design-sync`.
- It composes with `tag`: a hit carries every `tag` and none of `exclude_tag`.
- Invalid input: an empty entry, a bare `*`, a `*` outside a trailing
  `<namespace>:*`, or a tag named in both `tag` and `exclude_tag`.
- Decisions carry no tags, so it never affects them. It does not stand in for
  a `query` or `tag`.

Default task searches and `task:open` cover proposed, backlog, in-progress,
review, and blocked. `--all` / `all: true` adds done, rejected, archived, and
someday, covering every task status. Before filing a task or concluding a repair
was never done, use a bounded all-status pass so deferred work and closed history
also participate in the duplicate check. Explicit task statuses still override
`all`. Task listing has different defaults and is not an equivalent search.

Friction queries default to open; `--all` / `all: true` adds triaged and resolved.
The tool's `kind: friction` listing without a query already covers every friction
status unless an explicit `friction:` status narrows it, filtered by `tag` and
ordered by creation time then ID, with each hit carrying the full `record` and a
note reporting a listing cut at `limit`.

## Decisions

Kind `decision` finds earlier human decision requests by their words. A request
matches when every query term appears, case-insensitively, in its question,
topic, option labels and consequences, resolution note, request id or task id.
Hits are newest first, not ranked.

Each hit carries the request id as `id`, the question as `title`, the effective
state as `status`, a `summary` naming the task, the chosen answer and the answer
date, and a `snippet` of the matched text.

A query matches `answered` requests by default; `--all` / `all: true` adds
`open`, `superseded` and `expired` ones, and a `decision:<state>` status token
(such as `decision:superseded`) selects one state. Decisions carry no tags or
path, so `--tag` skips them and names `decision` in `skipped_kinds`. Kind `all`
includes decisions.

The search scans closed-request projections: it adds no index rows, writes no
history entry and `orbit search reindex` does not touch it.

Before raising a question with `orbit.decision`, search decisions for its
subject. When an earlier request answers the same thing, cite its id in the new
question and recommend the same option. Raise the question all the same: an
earlier answer is evidence, not a rule, and never answers a request. Read it in
full with `orbit.decision` action `show`.

Inside an Orbit-managed run, `workspaces` and `all_workspaces` are refused: drop
them and search the run's own workspace index. Outside a run, `workspaces` or
`all_workspaces` can widen search when advertised and authorized. Federated hits
identify their workspace; follow up through the owning workspace. Per-workspace
results are interleaved by rank.

For imports or restored task bundles, an operator can rebuild the index:

```bash
orbit search reindex
orbit doctor
```

Reindex replaces task chunks from the task store and reports task/chunk counts.
The `search-index` doctor check reports indexed tasks versus stored tasks.
Search requires no model download or separate process. The database keeps its
legacy `semantic.db` filename; see the [upgrade runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-50-schema-migration-notes.md#lexical-search-what-the-upgrade-changes) for migration details.
