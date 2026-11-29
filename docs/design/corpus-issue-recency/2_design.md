---
title: Corpus Issue Recency — Design
owner: codex
created_date: 2026-11-29
updated_date: 2026-11-29
last_validated: 2026-11-29
status: Draft
feature: corpus-issue-recency
doc_role: design
type: design
summary: Derive issue priority from reviewed occurrence days and encode it in the order of schema-1 index rows.
tags: [corpus-issue-recency]
related_features: [workspace-agent-corpus]
---

# Corpus Issue Recency — Design

This design specifies how the corpus generator would rank issues by their
latest recorded occurrence and how dispatch would consume that order. It builds
on [the existing reviewed batch and outbox](../workspace-agent-corpus/2_design.md#4-deterministic-writes-and-reviewed-batches).

## 1. Occurrence Source and Publication

The source is the issue's reviewed `## Occurrences` section. Today
`crates/orbit-core/src/app/agent/corpus_outbox.rs::recovery_corpus_appends`
puts the UTC timestamp in the outbox entry's `date` field.
`scripts/agent-corpus.py::materialize` writes that entry as fenced JSON with
a stable identity marker. Reviewed imports also use Markdown tables with a
`Date (UTC)` column, as in
[the published-candidate issue](../../agents/corpus/issues/0006-candidate-adoption-refused.md#occurrences).
Both representations contribute dates so an issue's historical rank carries
forward on the first regeneration.

The generator takes the maximum UTC calendar day across dated occurrence
records in that section. It reads the top-level `date` of marker-backed JSON
records and the date cell of each data row in a recognized occurrence table.
Accept a calendar date or an RFC 3339 timestamp, converting offsets to UTC
before taking the day. For legacy tables, also accept the UTC minute form
`YYYY-MM-DD HH:MM` and the day-only bound `YYYY-MM-DD (after HH:MM)`.
The day represents the date recorded in the occurrence, even when the
underlying incident time was only approximate.

An invalid date in a marker-backed record is a generation error that names
the issue file. The batch materializer validates incoming occurrence dates
before writing its proposals. Unsupported or undated legacy rows contribute
no date.
The generator reads dates only from these record fields. When the section
yields no usable date, a valid `first_seen` supplies the effective day.
An issue with neither source has unknown recency.

The batch author materializes pending appends or adds reviewed occurrence
rows, then regenerates the index in the same change. The generator owns the
derived order, and `--check` verifies that it matches the published records.
Regeneration uses the recorded occurrence day. Replaying a batch or importing
an occurrence that predates the latest recorded occurrence leaves the effective
day unchanged. A correction to the newest record can move the issue down.
Rank is visible to runs pinned to a revision that contains the reviewed
batch. A maintained `last_seen` frontmatter field
would add a second value for every writer to synchronize and would need a
backfill to capture dates already in the corpus.

## 2. Generated Order and Mixed-Version Dispatch

`scripts/agent-corpus.py::generate_index` currently emits the visible table
and machine rows in path order. The proposed generator keeps the table in
path order for browsing and changes the order of the machine rows. It emits
decision and guideline rows in their existing relative order, then issue
rows by effective day descending, with unknown days last. On the same day
or when both dates are unknown, the larger issue number comes first in a
numbered directory. An unnumbered directory uses ascending path order for
ties. Numbering and slugs retain their existing meaning, even if a backfilled
issue has an early `first_seen` and a high number.

The machine row prefix, exact JSON keys and schema marker
`<!-- agent-corpus-schema: 1 -->` stay as defined by
`crates/orbit-types/src/workflow/agent_corpus.rs::AgentCorpusRow`.
The generator adds a separate line, `<!-- agent-corpus-issue-order: last-seen -->`.
`crates/orbit-core/src/app/agent/corpus_outbox.rs::read_agent_corpus_rows`
already ignores lines outside its row prefix after checking the schema marker.
See [the decision](./4_decisions.md#recency-in-schema-1-row-order).

| Reader and pinned index | Dispatch behavior |
| --- | --- |
| Updated reader, index with the exact order marker | `read_agent_corpus_at` preserves generated row order and describes the issue order as latest recorded occurrence first. |
| Updated reader, index without the order marker | The reader uses the existing numbering check and descending-number sort for numbered issues. Unnumbered issues keep index order. |
| Older reader with numbering support, index with the order marker | The reader ignores the marker, decodes every row and sorts numbered issues by descending number. Unnumbered issues follow the generated order. |
| Older schema-1 reader that consumes rows as written, index with the order marker | The reader ignores the marker and follows the generated order. |

An unrecognized order marker takes the same fallback as an absent one. The
updated generator and reader can ship together. Old binaries can still
dispatch against the new index, and an updated binary can still dispatch
against an older pinned index. Regenerating with the old script removes the
order marker and restores the old row order. Index freshness checks use the
generator from the same checkout.

Claim admission already uses this reader in
`crates/orbit-core/src/application/tag_instructions.rs` and captures the
selected rows and text. A claimed worker consumes that capture as recorded,
so the owner's reader determines the order. The captured row and receipt
shapes stay compatible.

## 3. Selection Under the 8 KiB Limit

Dispatch keeps exact activity matching, excludes resolved issues and expands
decisions to current rules using the existing reader. It processes eligible
rows in order, with each decision document's current rule lines treated as
one unit. It counts UTF-8 bytes for the introduction and whole rendered rows,
and reserves space for the existing truncation notice within
`crates/orbit-types/src/workflow/agent_corpus.rs::MAX_AGENT_CORPUS_BYTES`.
At the first eligible row that would exceed the budget, it omits that row
and the entire remaining suffix, even if a later row would fit, and appends
the notice. The rendered text and auditing use the same selected prefix.

For example, if issue `0006` recurred on November 28 and `0050` was last seen
on November 20, `0006` comes first. If both were last seen on November 28,
`0050` comes first. When the limit falls within issues, the omitted suffix
contains issues with older or unknown effective days and any lower-priority
ties. If decision rules and guidelines fill the budget first, the suffix
can contain every issue.

## 4. Verification

Extend the generator checks in `scripts/test-agent-corpus.py` to cover JSON
and table dates, backdated replay, fallbacks and tie breaks. Assert that the
visible table order stays stable and schema-1 row keys are identical. Exercise
the marked and unmarked index through the dispatch fixture in
`crates/orbit-core/tests/runtime/decision_precedent/numbered_document.rs`.
Use a fixture that exceeds the cap to show a low-numbered recurrence displaces
a higher-numbered older issue. Include a first overflowing row followed by a
smaller row to check the suffix rule, and verify that the previous reader can
load the marked index and still orders numbered issues by descending number.

## 5. Concerns & Honest Limitations

- Ranking reflects published evidence. An overdue batch or an occurrence
  recorded only in prose can leave a recurring issue below the cutoff.
- Day precision deliberately treats two sightings on the same UTC day as
  equally recent. A legacy issue with no usable date ranks behind dated
  issues.
- A mixed-version fleet can omit different issues at the same revision.
  The owner capture fixes what a claimed worker receives, and the existing
  audit records the delivered paths and truncation for each dispatch.

## Task References

- [ORB-30470] — designs last-occurrence ranking and mixed-version dispatch.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
