---
title: Workspace Agent Corpus — Decisions
owner: Orbit
created_date: 2026-11-28
updated_date: 2026-11-29
status: Draft
feature: workspace-agent-corpus
doc_role: decisions
type: design
summary: "Decisions: a corpus document's id is its slug, not its file name"
tags: [workspace-agent-corpus]
---

# Workspace Agent Corpus — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

The other choices made so far are design prose in [2_design.md](./2_design.md).

## A corpus document's id is its slug, not its file name

**Recorded:** 2026-11-29 · [ORB-30379], [ORB-30380] · approved by Daniel on 2026-11-29 ("Yes, Option A"), not built
**Code anchors:** `scripts/agent-corpus.py`; `crates/orbit-core/src/app/agent/corpus_outbox.rs::read_agent_corpus_at`; `crates/orbit-core/src/application/task/decision/precedent.rs::locate_rule_file`

**Context.** Daniel asked for the corpus files to be numbered: "I think we need to number codebases/orbit/docs/agents/corpus/issues. to give us a better idea of first inception of the issue. that way, we can attribute higher relevance for newer issues over old ones." He extended it to decisions and guidelines, and added: "I prefer things ordered, better if logically ordered and in the order of inception." A file name was the document's identity everywhere: a decision topic was the file stem, the outbox wrote to the fixed path `decisions/orbit-requests.md` in every workspace, and appends waiting in task history carried the old paths. Activity injection listed rows in path order and cut at 8 KiB, so numbering oldest first with no other change would have cut the newest issues.

**Decision.** A file is `NNNN-<slug>.md`, and the slug alone is the document's id. The number orders the directory by inception and nothing looks a document up by it. Topic references, the outbox target and waiting appends keep the slug, and the generator, the materializer and the rule lookup find the file by slug. Activity injection lists numbered issues newest first. Asked in the chief's chat on 2026-11-29 "Number the corpus by Option A: number in the name, slug as the id, newest first?", Daniel answered "Yes, Option A".

Two alternatives were offered. Making the number part of the id needs less lookup code, but it changes the outbox target, so every other workspace must rename its seed topic and the release is a breaking one. Keeping the names and adding only `first_seen` avoids every id question, but the file listing stays alphabetical, which is not what he asked for.

**Consequences.**

- An unnumbered corpus in another workspace keeps working, and the change is not breaking under `RELEASING.md`: no command, tool schema, index schema or layout changes.
- A reader who sees `0001-orbit-requests.md` on disk and `orbit-requests` in a topic reference is looking at the same document.
- Cost: lookup by slug in the generator, the materializer and the rule lookup, where a path was enough before.
- Cost: two open changes can take the same next number, and the second must renumber when the generator refuses it.
- Cost: order stands in for relevance. An old issue that recurred yesterday is still listed after newer ones.

## Task References

- [ORB-30379] — numbered names: generator checks, lookup by slug, issues injected newest first. Not built.
- [ORB-30380] — renames Orbit's own corpus with `first_seen`. Not built.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
