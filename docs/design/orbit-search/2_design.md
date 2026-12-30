---
title: Task Search — Design
owner: codex
created_date: 2026-11-28
updated_date: 2026-12-30
status: Draft
feature: orbit-search
doc_role: design
type: design
summary: "Index of the task-search mechanisms: the regenerable FTS5 index, deferred repairs, ranked candidates and federated fan-out"
tags: [orbit-search]
---

# Task Search — Design

The task-search mechanisms are described in [1_overview.md](./1_overview.md), which was
written before the STD-06@5 scaffold existed. This doc names where each one lives and
records the limits. Decisions that qualify are kept in [4_decisions.md](./4_decisions.md).

## 1. Index and maintenance

Task writes normally refresh the SQLite FTS5 index after releasing task
and admission locks. If the search shard or SQLite stays busy, the task
remains saved and Orbit marks it for repair. An owner sweep or a later write
can settle that mark. A manual rebuild refreshes the corpus and leaves marks
in place. See [1_overview.md §2](./1_overview.md#2-core-concepts) for
claim-backed writes, partial sidecar coverage and retry behavior.

## 2. Query surfaces

Ranked candidates, partial-match labels, workspace fan-out and the CLI/MCP declaration are
mapped to their sources in [1_overview.md §3](./1_overview.md#3-at-a-glance).

Proposed by [ORB-30021] and built by [ORB-30030]: the `decision` kind finds decision requests by a scan of their
closed projections, with no rows in the FTS index and nothing for `orbit search reindex` to
rebuild. It matches answered requests by default and is read-only
([decision history §4](../human-decision-channel/specs/decision-history.md#4-search)).

## 3. Concerns & Honest Limitations

- Task search is lexical. SQLite FTS5 BM25 ranks indexed task chunks containing all query
  terms; when a multi-word query has fewer than the requested full matches, an any-term
  FTS5 pass can add partial matches after them.
- A literal substring supplement follows the BM25-ranked hits. It can match inside a token
  and in comments, external references, or artifact manifest paths. It uses case-insensitive
  Unicode matching and preserves the query's raw whitespace; tasks without indexed sidecar
  fields use the same substring semantics through the bundle matcher.
- Index chunks do not keep the whitespace at their boundaries, so a query containing whitespace
  can cross one unseen. For a task with a field split into several chunks, the bundle matcher
  settles such a query when the chunks hold its three longest words but no single chunk holds the
  whole query. That search reads those tasks' documents.
- The any-term pass accepts at most 32,000 words. A longer query that needs it is refused as
  invalid input.
- There is no semantic inference backend. Tasks are found through token, partial-term, or
  literal substring matches; search does not infer synonyms.
- The index is disposable: after an import or restore it covers only what a rebuild
  re-indexes.

## Task References

- [ORB-30021] — proposed the `decision` search kind.
- [ORB-30030] — built the `decision` search kind.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
