---
title: Workspace Agent Corpus — Design
type: design
owner: Orbit
created_date: 2026-10-31
updated_date: 2026-11-29
status: Draft
feature: workspace-agent-corpus
doc_role: design
summary: "Corpus layout and schema, pinned exact-activity injection, the task-history append outbox and reviewed batches, curated decision rules and the Library boundary"
tags: [workspace-agent-corpus]
---

# Workspace Agent Corpus — Design

This doc holds the mechanisms behind [1_overview.md](./1_overview.md), which states the problem, the goal and the phasing.

## 1. Corpus layout

A workspace keeps reviewed operational knowledge in `docs/agents/corpus/`:
`INDEX.md`, `issues/<mechanism>.md`, `decisions/<topic>.md` and
`guidelines/<topic>.md`, where each name may carry a number
([Names, numbers and ids](#names-numbers-and-ids)). One issue describes one mechanism; its occurrences are
entries on that document, not separate incident documents. Nothing is enabled
by default. This is a repository corpus plus deterministic append outbox, not a
revival of the retired native project-learnings inference subsystem.
[ORB-20637] implements this corpus: the documents, pinned injection and the
append outbox.

### Names, numbers and ids

Daniel approved numbered names on 2026-11-29. [ORB-30379] implemented
support for them. [ORB-30380] numbered Orbit's own corpus files.

- **A file is `NNNN-<slug>.md`**: a four-digit number, a hyphen, then the
  lowercase mechanism or topic slug. Each of the three directories counts from
  `0001`, so a directory listing reads in the order its documents were numbered.
- **The number follows inception.** A workspace numbers its existing documents
  once, in the order of `first_seen` (§2). After that a new document takes the
  next number in its directory. A number is never changed or reused, also when
  the document is resolved or superseded.
- **The slug is the id, and the number is not part of it.** A decision topic is
  its slug, so `orbit-requests/<rule>` names a rule whether the file is
  `orbit-requests.md` or `0001-orbit-requests.md`. The outbox still writes
  `decisions/orbit-requests.md` (§4). A slug is unique within its directory.
- **An unnumbered corpus stays valid** and behaves as it did. A directory holds
  numbered files or unnumbered files, never both.

Git cannot supply inception: 39 of Orbit's 60 issue files were first added on
one day by the backfill. The occurrence records can, which is why the order
comes from `first_seen`.

## 2. Schema and generation

Every document has YAML frontmatter with `type` (`issue`, `decision`,
`guideline`), `applies_to` (nonempty list of exact activity names), `status`
(`active`, `draft`, `resolved`, `superseded`) and `links` (list of source links,
possibly empty). The first heading names the document. An issue may declare
`match_infra_class: lock_busy` or `store_locked`, the engine's existing typed
classification. This optional field is the structured mechanism-match contract;
it does not accept an agent's diagnosis or message as a match.

A numbered document also has `first_seen`, a `YYYY-MM-DD` date ([ORB-30379]).
For an issue it is the date of its earliest occurrence. For a decision it is
the date of its first human answer. For a guideline it is the day it was
adopted. It records what the number was assigned from and is set once. A
document found later with an earlier `first_seen` still takes the next number,
so the generator does not require numbers and dates to agree.

Issues have Signature, Mechanism, Resolution, Fix task and Occurrences sections.
An occurrence records date, task, run, matched signature and outcome. Decisions
have Scope and Entries sections; entries record question, options, chosen option,
human note, task, run and request binding. Guidelines have Rule, Rationale and
Escalation sections. New mechanisms and guidelines are reviewed PR changes.
A landed cause fix changes its issue to `status: resolved`; history stays in Git.

The generator requires Python 3 and PyYAML, the same tooling dependency used
by auto-task body-history generation. `scripts/agent-corpus.py` validates frontmatter and sections and generates the
index table and versioned JSON row comments from the same rows. `make docs-index`
runs it, and `scripts/generate-doc-indexes.sh --check` (also in `make ci-guards`)
fails on stale rows. Never edit the index by hand. Other workspace repositories
can use `--repo-root` and `--corpus` with the same generator.

For numbered names ([ORB-30379]) the generator refuses, naming the file:

- two files in one directory with the same slug;
- a directory that holds both numbered and unnumbered files;
- a number used twice in one directory;
- a numbered document without a valid `first_seen`.

The index table and its rows stay in path order, which for a numbered directory
is number order. The row JSON keeps its keys and the schema marker stays `1`.
The runtime row type refuses unknown fields
(`crates/orbit-types/src/workflow/agent_corpus.rs::AgentCorpusRow`), so a new
row field would make an older binary refuse dispatch. Order is therefore read
from the path after checking `first_seen` in document frontmatter, and `first_seen` is not in the row. A directory with a digit-prefixed filename and no `first_seen` evidence is treated as legacy: the filename alone cannot distinguish a legacy slug from a numbered name with a missing date. Once any numbered filename carries `first_seen`, all numbered names in that directory require a valid date and mixed forms are refused.

## 3. Pinned injection

`workflow.agent_corpus` maps exact activity names to a repository-relative
`INDEX.md` path. A workspace has one corpus, shared by all mapped activities.
The host reads that file at the run's recorded worktree base commit (HEAD only
when a run has no recorded base). Task fields and worktree edits never supply
injected text. An owner captures selected rows and refusals at claim admission;
a claimed worker uses that capture, never its own corpus mapping. An older
owner's missing capture retains the existing tag-capture compatibility fallback.

Dispatch appends only rows whose `applies_to` includes the exact activity;
resolved issue rows are excluded. A decision document contributes one line per
current rule and nothing else. A decision document with no current rule is
omitted. Current means `status: current`, `review_by` has not passed, and
every `depends_on` digest still matches. Implementing (`agent_implement`) and recovery
(`final_recovery`) use the same dispatch boundary. `triage_escalation`
is the current triage activity name; `pilot_warning_triage` is only an example.
An unmapped activity, an unset key, or no matching rows adds no section or audit
event. Missing, malformed or oversized configured indexes refuse dispatch.

The configured path is at most 512 bytes; the index read limit is 1 MiB. Injected text is capped at 8 KiB, independently
of tag instructions. The reader appends whole rows and adds a truncation note
when it omits rows.

With numbered issues the order changes ([ORB-30379]): decision rule lines and
guidelines come first in index order, then issues newest first, highest number
first. An agent meets the most recent mechanisms first, and the 8 KiB limit
omits the oldest issues. The opening line of the injected text says that issues
are listed newest first. Rows carry no date. The reader checks the pinned issue frontmatter for `first_seen` before treating digit-prefixed paths as numbered; unnumbered issues keep index order.
Age alone never removes a row: an old mechanism that is still active is still
delivered, and `resolved` already excludes the fixed ones. Listing issues oldest
first would let the limit omit the newest ones; at 37 rows and about 5.2 KiB,
`final_recovery` in Orbit's corpus is roughly 20 issues from the limit. The
dispatch reader does the ordering, so an older binary reads a numbered index and
lists it oldest first.

The audit event
`activity.agent_corpus_applied` records activity, step, index path, base revision,
delivered document paths, SHA-256, byte count and truncation. The run audit trail
is the receipt; it does not assert the agent actually opened every document.

## 4. Deterministic writes and reviewed batches

The write path is a **task-history sidecar outbox, then one reviewed batch PR**.
There are no automatic commits, merges or new merge gates on `agent-main`.
This reuses the existing task-history store and lock; it adds no store or crate
edge. The index remains a repository artifact, never a view of unreviewed data.

When the human-answer apply step records `decision_answered`, the same task
record update appends a system `agent_corpus_append` history entry. It targets
`decisions/orbit-requests.md`. The entry derives from the accepted request and
human resolution, including all offered options and the note, not an agent's
recommendation. Rejected, expired or automated answers write no corpus entry. A precedent
answer is not a human answer and writes no corpus entry.
Decision source history remains authoritative if later batch publication fails.
With the config unset, no outbox entry is written. Request identity makes
materialization idempotent. The seed topic must exist before materialization.

Final recovery already receives the engine's `TransientInfraBlock`, never from
agent output. The deterministic applier matches its typed class against the
pinned issue rows, and records a system append beside the applied recovery
record in the same update. It carries date, task, run, step, matched class and
actual outcome (`escalated`). Replay writes no duplicate. Unknown classes and
resolved or unmatched issues produce no append. This contract owns the match
producer; it does not rely on the related decision-request task to create one.
Other structured producers can use the same outbox contract in future changes;
free-text recovery output cannot create an automatic occurrence.

An operator or a corpus batch task exports relevant owner task histories with
`orbit.task.show` (`fields: ["history"]`) into JSON under `.orbit/tmp/`. For
example, after saving a task-show response to `.orbit/tmp/corpus-history.json`:

```sh
python3 scripts/agent-corpus.py --records .orbit/tmp/corpus-history.json
```

Repeat `--records` for a batch of task exports, or supply a JSON array. The
materializer accepts only system outbox entries, validates destination paths and
sections, appends structured JSON entries under Occurrences or Entries, and
regenerates the index. Stable hashed identity markers make retries harmless.
It never deletes source history or acknowledges a pending append before a PR
lands. Keep the outbox indefinitely; later exports and retries are safe. Before
a reviewed batch lands the append is durable in the sidecar, not yet injected.
Materialization requires an existing reviewed topic; new issues must be authored
and reviewed first. Validate generated indexes before ordinary PR delivery.

The materializer finds a record's destination by directory and slug
([ORB-30379]). A record written for `decisions/orbit-requests.md` lands in
`decisions/0002-orbit-requests.md` when that file has the slug. Records written
before a rename therefore still land, and their identity markers do not change,
so replaying an append leaves the file unchanged. The workspace-local
pilot-block-patterns pass names the next free `NNNN-` number for a new mechanism
in a numbered `issues/` directory and uses the plain slug in an unnumbered one.
The generator refusals in §2 guard the directory regardless of which writer
creates a document.

When the effective `workflow.agent_corpus` mapping names a tracked corpus index and
the workspace provides `scripts/agent-corpus.py`, the workspace-local pass proposes
**every observed group** for that mapped corpus, independently
of the five-fix-task cap or recurrence threshold. New
mechanisms receive a follow-up task naming the exact issue-document path; known
mechanisms receive evidence-backed occurrences. [ORB-25391] moved new topics to
follow-up tasks, and [ORB-25426] made their paths follow the mapped corpus.
Agent-authored synthesis is a reviewed proposal, not an automatic append. It also materializes pending deterministic appends when exported source
histories are available. Counts and source links must agree with its report;
its report artifact alone is not the corpus. Historical blocked-task backfill
is separate and does not happen implicitly during injection. [ORB-20650]
backfilled the past month of blocked and escalated tasks. [ORB-22229] made the corpus
step conditional on those prerequisites: when either is missing, the pass records
which prerequisite is absent, still attaches its report and cursor, completes its
other rules and leaves the worktree clean; it does not create a corpus.

The task pilot's input states that same effective mapping for a task whose
description depends on the corpus, or that none is set. It also states it for
a pilot-block-patterns task. The pilot does not read untracked workspace
configuration to rediscover the mapping, and it does not warn that the
mapping is unestablished. With a mapping, a pilot-block-patterns pass is not
a no-diff deliverable and the pilot does not add `no-diff-expected`. Without
a mapping, a clean pass may still be tagged `no-diff-expected`. The pilot's
write only appends tags, and a task that already carries `no-diff-expected`
stays out of later automatic pilots, so a tag written before the mapping
was set remains until an operator removes it.

## 5. Curated decision rules

Raw decision history, including Entries, is not a rule and is not authority.
A rule lives in an optional `## Rules` section of `decisions/<topic>.md`, one
fenced YAML document per rule. The corpus generator does not require that
section, so a history document with only Scope and Entries stays valid. The
topic is the file's slug (§1): a `topic/rule` reference and a bare rule id find
their file by slug, numbered or not ([ORB-30379]). A
rule has:

- `id`: a slug unique inside the topic file
- `question`: the question pattern this rule answers
- `answer`: the option id the rule chooses
- `why`: why that option is the rule
- `citations`: each human answer it was built from (`task`, `date` as
  `YYYY-MM-DD`, `option`)
- `depends_on`: `path` (a repo-relative file) or `config` (a dotted key),
  each with the SHA-256 digest last confirmed
- `status`: `current`, `stale`, or `superseded`
- `review_by`: `YYYY-MM-DD`
- `auto`: defaults to false. Consolidation never sets it
- `auto_set_by`: `operator` only when the operator set `auto`

A weekly workspace-local auto-task proposes rule edits [ORB-20747]. It is not a shipped
default. The template is
[`references/decision-precedent.auto-task.yaml`](references/decision-precedent.auto-task.yaml).
An operator copies it into `.orbit/auto_tasks/` and enables it
there. The run calls `orbit decision consolidate`, which prints proposed file
text and writes nothing. In a numbered decision directory, consolidation
keeps existing paths and gives new topics the next number and the human
answer date as `first_seen`. A pull request is where a rule change is reviewed and
lands as corpus guidance; an operator may stage a local curation edit with
`orbit decision rule-auto`, but auto-answer reads only the version at its pinned
integration revision. A human merge is the curation step. [ORB-20822] repaired
precedent auto-answer to read decision documents and path dependency digests at
the workspace's pinned integration revision, never from working-tree edits. The revision resolver prefers
the fetched origin base branch, then the local base branch, then HEAD
(`application/task/base_revision.rs::workspace_base_revision`). Config dependency
digests still read current workspace configuration. Consolidation and `rule-auto`
read the working tree as proposal/curation surfaces; their edits must land before
auto-answer can use them.

Each run re-checks every rule. A later human answer that chooses a different
option marks the old rule `superseded` (its id is renamed and `auto` is
cleared) and writes a new `current` rule. A rule whose `depends_on` digest no
longer matches, or whose `review_by` has passed, becomes `stale`. An already
superseded rule stays superseded. Replaying an answer a rule already cites
(the default history run does) changes nothing: [ORB-21053] repaired replay
idempotence and routing to an existing unique bare rule id. Only a new human answer
later than the recorded citation refreshes a rule's digests and review date,
and a stale rule is otherwise
re-confirmed by an edit in that pull request. A bare topic that names a rule
id held by exactly one decision file updates that file's rule; otherwise it
keeps the `topic/topic` default. Only a `current` rule whose review date has not passed and
whose digests still match is injected or cited.

An older replay cannot replace a choice with a later human citation already
recorded for that rule id, including a citation kept in its superseded
history; [ORB-21064] repaired that partial-history chronology case.
Consolidation still emits proposal text only; a human merge is the
curation step.

`auto: true` is operator-only (`orbit decision rule-auto`). An agent cannot
set it, and neither can the precedent actor. For a newly raised agent request,
`orbit.decision` action `raise` tries precedent when the request has a topic.
If it names a `topic/rule` reference, or a rule id that appears in exactly one decision
file, and that rule is one such current rule whose answer is one of the
request's options, Orbit can answer immediately with that option. A deduplicated
open request is returned unchanged, without another precedent attempt. Requests
outside the agent-request gate, or offering the reserved `accept-findings`
answer or an option with a land action, remain open even if a rule matches;
these eligibility checks happen before rule matching. Matching a topic
equal to a topic file's slug does not suffice [ORB-20823]. The history
actor is `precedent`, not a human. The record carries
the rule id, the rule's citations, and that the operator approved the rule. A
comment tells the operator how to reverse it. A non-auto, stale, superseded,
ambiguous, or non-option match leaves the request open. Reversal is
`orbit decision reverse`, operator-only. It re-opens the request and restores
the task status from before the precedent answer.

## 6. Authority and Library boundary

This corpus holds Orbit issue mechanisms, Orbit decision-request history and
standing workspace judgement rules. Daniel's product direction and general
office knowledge remain in the orbit-office Library. No Library read or write
is introduced. Only a current rule may be cited. Raw entries never answer a
new request. A current rule the operator marked auto may answer an eligible
newly raised agent request that names it exactly; other corpus matches leave
the request open.
Separately, [ORB-21097] shipped default-off, operator-enabled category assistance
through the `model` actor
([precedent-decision scope](../_archived/decision-assistance/specs/precedent-decisions.md));
it was removed with decision assistance in [ORB-22808].
Task tags, comments and result messages cannot write trusted corpus
text or select an arbitrary revision for injection.

## 7. Open question: which additional structured append producers are needed?

Numbered names and newest-first issues are implemented in [ORB-30379].
[ORB-30380] numbered Orbit's own corpus. Additional structured append
producers remain an open item and require separately scoped work.

### Verification of numbered names

[ORB-30379] proves these with tests, on fixtures and never on a live corpus:

- an unnumbered corpus generates the same index and injects the same text as
  before the change;
- each of the four generator refusals in §2 names its file;
- the row JSON keeps its keys and the schema marker reads `1`;
- an append record written for an unnumbered path lands once in the numbered
  file with that slug, and a replay adds nothing;
- a `topic/rule` reference finds its rule in a numbered decision file;
- numbered issues are injected highest number first after the decision and
  guideline rows, and at the size limit the omitted rows are the lowest numbers.

[ORB-30380] changes documents only. Its checks are the generator's `--check`
and the link check.

## 8. Concerns and honest limitations

- An append is durable in task history before publication, but is not injected until
  its reviewed corpus change lands. Materialization needs an existing reviewed topic.
- Injection records what guidance was delivered, not whether an agent read or followed it.
- Missing, stale, ambiguous or inapplicable precedent leaves a new request open for a human.
- Inception is not recurrence. An old issue that happened again yesterday is still
  listed after newer ones. Ranking by last occurrence needs a structured last-seen
  value and a new index row field, which an older binary refuses.
- Two open changes can take the same next number. The generator refuses the second,
  which must take the following number.
- A number says when a document entered the corpus, not how old its subject is. A
  mechanism documented late has a high number and an early `first_seen`.

## Task References

- [ORB-20637] — implements the activity-scoped corpus, pinned injection and the deterministic append outbox.
- [ORB-20650] — backfills the corpus from the past month of blocked and escalated tasks.
- [ORB-20747] — adds weekly decision-rule consolidation, staleness checks and opt-in auto-answer.
- [ORB-20822] — pins precedent auto-answer rules and path digests to the workspace integration revision.
- [ORB-20823] — removes the topic-file-stem match from precedent auto-answer; a bare rule id must appear in exactly one decision file.
- [ORB-21053] — prevents replay from refreshing rule authority and routes unique bare ids to existing rules.
- [ORB-21064] — preserves newer curated choices during partial-history replay.
- [ORB-21097] — adds separately enabled category assistance through the model-answer route.
- [ORB-22229] — conditions pilot-block-patterns corpus proposals on the mapped corpus and script.
- [ORB-22808] — removes decision assistance and its category-assistance route.
- [ORB-25391] — moves new corpus issue documents to specifically scoped follow-up tasks.
- [ORB-25426] — derives follow-up paths from the mapped corpus directory.
- [ORB-30379] — numbered names, generator checks, lookup by slug and newest-first issue injection.
- [ORB-30380] — numbered Orbit's own corpus with `first_seen`.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
