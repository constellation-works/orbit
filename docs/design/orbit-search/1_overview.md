---
summary: "Lexical task search using SQLite FTS5 BM25."
type: design
title: "Task Search — Overview"
id: DS-05
owner: codex
created_date: 2026-05-09
updated_date: 2026-12-30
last_validated: 2026-12-12
status: Accepted
stage: shipped
next: "—"
feature: orbit-search
doc_role: overview
tags: ["orbit-search"]
---

# Task Search — Overview

Orbit's lexical task search is shipped. [ORB-12742] removed the semantic
stack while retaining SQLite FTS5 BM25; [ORB-11027] delivered cross-workspace
search, [ORB-14596] added the labelled partial-match fill, and [ORB-30030]
added the decision kind. No committed implementation slice remains pending.

## 1. Motivation

Task lookup and duplicate checks need ranked, non-adjacent word matching without
an inference service. The index is disposable: task records remain authoritative,
and a rebuild restores search coverage after an import or restore.

## 2. Core Concepts

`orbit-search` owns a regenerable SQLite index of task text. Task mutations
synchronously replace the title, description, acceptance criteria, plan, and
execution summary chunks. That includes claim-backed evidence writes ([ORB-24482]): a
committed claim mutation (a worker update, an evidence or settlement write, an
accepted handoff, and any deferred branch observation it lands in the same
commit) re-indexes its task from the settled row before returning, so the
recorded sidecar coverage — comment bodies and artifact paths — vouches only
for chunks the index currently holds. A replayed claim mutation commits
nothing and leaves the index untouched.

Ordinary task updates index as a post-lock effect. Resident seat admission
extends the thread’s post-commit queue around the seat file lock. Task writes
inside nested admissions or separate task commits share that queue, with one
index action per task and index path. The outermost scope drains it after
releasing the seat, host, partition and bundle locks. Indexing then reads the
current task and sidecars under a per-task sharded search-index lock
(`.search-index-locks/shard-XX`) and writes to `semantic.db`, so an older
attempt cannot replace newer text and SQLite contention cannot stall unrelated
reads, task locks, or same-partition admissions. If the sidecar row cannot be
read, a readable current task is indexed without sidecar coverage and any
pending repair remains due.
Paragraph-first word chunks are bounded to 256 words;
long paragraphs overlap by 32 words. SQLite triggers maintain the external-content
`corpus_fts` table over `chunks`. Each task replacement and a complete task rebuild
are transactional. If index contention outlasts the busy timeout, the saved
task records a durable repair mark in a brief boundary entry and then probes
the host clock manager outside task, partition and seat admission locks before emitting its
warning; when the host clock is installed and enabled
(schedulable), the owner scheduler retries from its current state, continuing
past an unreadable task or a contended search shard. Scheduled repair does not
wait for a held shard, and its independent search connection bounds SQLite busy
waits during both index open and writes by the remaining tick time (and the
normal SQLite busy timeout). A database-wide busy failure ends the pass after
that one bounded wait. Pending marks remain for later ticks; other filesystem
and task-store operations are cooperative and can finish after the deadline. When no scheduled sweep is active on the host (clock not
installed, disabled, or unschedulable), the warning names
`orbit search reindex` and the mark stays until the task is written again or
`orbit search reindex` runs. Other index failures retain their existing warnings
and recovery; `orbit search reindex` repairs coverage after imports or restores
and removes stale sources.

Search quotes whitespace-separated query terms individually and joins them with
FTS5 AND, preserving non-adjacent matching. BM25 chunk order rolls up to first-hit
task order. Core reads the ranking in bounded pages and applies status, tag, and
path filters as it goes, so filtered-out chunks cannot starve the result page.
It then appends literal substring matches: from the index for covered tasks, and
through the bundle matcher for unindexed tasks and for a match that may cross a
chunk boundary. If fewer than the requested limit survive,
a multi-word query runs an FTS5 OR pass. Partial hits follow all full matches,
ordered by the number of query terms matched in the best chunk, then BM25 and
chunk id. Term counts use FTS5 itself, preserving its token and phrase semantics.
The CLI MATCH column and `orbit.search`'s `matched_by` labels identify partial
hits and their counts (for example `["partial", "terms:3/6"]`). A full page skips
the OR pass. [ORB-14790] bounded that pass to one query of at most 20 ranked
chunks per requested result; partial matches beyond that window are not offered
when filters reject the window. Frictions retain case-insensitive substring
matching, requiring adjacent words. Empty multi-word results and partial results carry one short
next-step sentence in `notes`; the full matching rules live in the orbit skill's search reference
([ORB-26665] moved them out of the note). An empty multi-word
default search can carry the default-status-filter hint ahead of that sentence.
The hint is given when the request widened to every status would match at the
same `limit` and `offset`, so the task probe keeps the requested limit: it sizes
the OR window.
Federation interleaves per-workspace rankings and attributes each hit.
The `decision` kind does not use this index. It scans closed decision-request
projections, newest first, and matches answered requests by default ([ORB-30030]).

The index retains `semantic.db` for persisted-path compatibility. The first
writable open migrates earlier FTS layouts and removes the obsolete `embeddings`
and `id_allocations` tables; vacuum runs when either existed. Read-only runtimes can search an
existing index, while an unavailable index uses the bundle substring fallback.
See [upgrade guidance](../../runbooks/RB-50-schema-migration-notes.md#lexical-search-migration).

The public query mode is lexical. There is no inference backend, download,
background worker, or separate executable. Friction retrieval is unchanged.

## 3. At a Glance

All rows describe landed behavior at the current integration checkout.

| Concern | Current source | Task |
|---------|----------------|------|
| Lexical index, transactional replacement/rebuild, chunking and legacy-schema migration | [lexical/](../../../crates/orbit-search/src/lexical/) | [ORB-12742] removed the semantic stack and retained lexical search; [ORB-24482] kept search current after claim-transaction evidence writes; [ORB-24636] recorded sidecar coverage on unchanged-text writes |
| Ranked task candidates, bundle supplementation and partial-match labels | [search/candidate.rs](../../../crates/orbit-core/src/app/search/candidate.rs) | [ORB-14596] added partial matches; [ORB-14790] bounded their scan |
| Workspace-scoped fan-out and interleaving | [search/federated.rs](../../../crates/orbit-core/src/app/search/federated.rs) | [ORB-11027] delivered federated search |
| Reindex and unified task/friction search entry points | [search/runtime.rs](../../../crates/orbit-core/src/app/search/runtime.rs) | [ORB-12742] retained the lexical query and rebuild surfaces |
| CLI/MCP operation declaration | [governance/search.rs](../../../crates/orbit-common/src/governance/search.rs) | [ORB-15942] migrated search to the operation registry |
| Decision-request scan, outside the FTS index | [search/decision.rs](../../../crates/orbit-core/src/app/search/decision.rs) | [ORB-30030] built the decision kind |

## Task References

- [ORB-11027] — delivered cross-workspace federated search with workspace attribution.
- [ORB-12742] — removed semantic inference and retained synchronously maintained FTS5 task search.
- [ORB-14596] — added partial task matches and accurate per-kind query notes.
- [ORB-14790] — bounded the partial-match scan without changing full-match priority.
- [ORB-15942] — derived the search CLI and tool surfaces from the operation registry.
- [ORB-24482] — kept task search current after claim-transaction evidence writes.
- [ORB-24636] — recorded sidecar coverage on unchanged-text writes so the indexed fast path stays sound.
- [ORB-26665] — moved the full matching rules out of the zero-hit note into the orbit skill's search reference.
- [ORB-30030] — built the decision search kind over closed decision-request projections.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
