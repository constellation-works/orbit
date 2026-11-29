# Configuration: activity-scoped agent corpus

## Contents

- [Activity-scoped agent corpus](#activity-scoped-agent-corpus)
  - [Verify a mapped activity](#verify-a-mapped-activity)
  - [Proposed corpus updates versus reviewed repository changes](#proposed-corpus-updates-versus-reviewed-repository-changes)

## Activity-scoped agent corpus

`[workflow.agent_corpus]` maps exact workflow activity names to a shared,
committed workspace corpus index (`INDEX.md`); mapped activities receive
bounded workspace knowledge (issue mechanisms, current decision rules,
guidelines) at dispatch. Unset by default: no activities mapped, nothing
injected. Do not enable or populate it on a live workspace unless the operator
asks.

```toml
[workflow.agent_corpus]
agent_implement = "docs/agents/corpus/INDEX.md"
final_recovery = "docs/agents/corpus/INDEX.md"
task_pilot = "docs/agents/corpus/INDEX.md"
triage_escalation = "docs/agents/corpus/INDEX.md"
```

- **Authoring and layering:** edit `<workspace>/.orbit/config.toml` (or
  `~/.orbit/config.toml`) directly. Like `[workflow.tag_instructions]` and
  `[workflow.review_skip_tags]`, it is TOML-only: absent from
  `orbit config keys`, not read or written by `orbit config get`/`orbit config set`,
  so a key-only audit misses it. Global and workspace files layer per activity
  key (a workspace entry replaces the global one), and the merged table is
  validated whenever configuration loads (`orbit config show`, `orbit doctor`).
- **Limits and admission rules:** at most `32` mapped activities. Each key is
  a non-empty exact activity name of ASCII letters, digits and `_`. Every
  mapped activity must point to the **same** repository-relative path ending
  in `/INDEX.md` (at most `512` bytes, `/` separators, a leading `./`
  stripped, no leading `/`, `\`, NUL, empty, `.` or `..` segments). Different
  index paths or any violated limit fail configuration loading.
- **Exact activity matching and pinned source:** only exactly mapped
  activities are checked; unmapped ones receive nothing. On an owner or local
  run, the host reads `INDEX.md` (and referenced decision documents) from the
  commit at the run's recorded worktree base revision (`base_sha` from the
  `worktree` step, or `HEAD` only when no base is recorded). Uncommitted
  worktree edits, task fields, comments, tags and agent output never supply
  corpus text. The `INDEX.md` blob at that revision must be valid UTF-8, at
  most `1 MiB`, and carry `<!-- agent-corpus-schema: 1 -->` with generated
  `<!-- agent-corpus-row {...} -->` JSON row comments (`type` of `issue`,
  `decision` or `guideline` with relative `.md` paths under `issues/`,
  `decisions/` or `guidelines/`, `status`, `applies_to`, `title`, `links`,
  optional `match_infra_class`); a missing, oversized or malformed index
  refuses dispatch for the mapped activity.
- **Document names:** each type directory uses `<slug>.md` or
  `NNNN-<slug>.md`. Numbered documents start at `0001` per directory and
  require `first_seen: YYYY-MM-DD`. Slugs and numbers are unique per
  directory. Use the slug in `topic/rule` decision references.
- **Claimed runs:** at claim admission the owner resolves each mapped
  activity's corpus injection at the claim's authoritative base revision,
  alongside tag instructions, and records it in the claim receipt. The claimed
  worker uses those captured rows, not its own `[workflow.agent_corpus]` or
  checkout; it falls back to local configuration, with a warning, only when an
  older owner's receipt captured none.
- **Filtering and 8 KiB byte bound:** dispatch selects index rows whose
  `applies_to` includes the exact activity name and omits `issue` rows with
  `status` `resolved`. A `decision` row contributes one line per `current`
  citable rule in that document at the pinned revision (`status: current`,
  `review_by` not passed, every `depends_on` path or config digest matching);
  a decision document with no current rules, or unreadable, is skipped without
  failing dispatch, and raw decision history is never injected as rules. With
  numbered issues, decision rule lines and guidelines keep index order at the
  top, then issues from highest to lowest number, and the opening line says
  issues are newest first. With unnumbered issues, all rows keep index order.
  The text is capped at `8 KiB` (`8,192` bytes) independently of tag
  instructions: when the next row would exceed `8,192` bytes (including room
  for the notice), remaining rows are omitted, `truncated` is `true`, and
  `[Corpus truncated at 8192 bytes; remaining rows omitted.]` is appended. If
  no rows match, nothing is injected and no audit event is emitted.

### Verify a mapped activity

1. Confirm configuration loads cleanly:

   ```bash
   orbit config show
   orbit doctor
   ```

2. After a run executes a mapped activity, inspect its
   `activity.agent_corpus_applied` event in the v2 audit trail (`orbit run show`
   prints no corpus line):

   ```bash
   orbit run events <run_id> --type activity.agent_corpus_applied --json
   orbit run events <run_id> -s <step_id> --type activity.agent_corpus_applied --json
   orbit run trace <run_id>
   ```

   Each event (`body_kind: "agent_corpus_applied"`) records `step_id`,
   `activity_name`, `index` (the configured `/INDEX.md` path), `revision` (the
   pinned base SHA read), `paths` (delivered rows' relative document paths),
   `sha256` and `bytes` (lowercase hex SHA-256 and byte length of the injected
   block; the prompt text stays out of the audit store), and `truncated`
   (`true` when rows were omitted at the 8,192-byte bound, `false` otherwise). An unmapped
   activity, or a mapped one with zero matching active rows, writes no event.

### Proposed corpus updates versus reviewed repository changes

While `[workflow.agent_corpus]` is configured, two deterministic host paths
record `agent_corpus_append` entries in task history (`orbit task show <task-id> --json`):

- **Human decision answers:** when a human resolves a decision request
  (`decision_answered`, excluding automated or precedent answers, model-answer
  reviews and resident-authority grants), the same task update records a
  proposal targeting `decisions/orbit-requests.md` (`Entries` section),
  resolved by slug even when the filename is numbered.
- **Typed recovery matches:** when `final_recovery` is mapped and the engine's
  typed `TransientInfraBlock` classification matches an unresolved `issue`
  row's `match_infra_class` for `final_recovery`, the task update records an
  occurrence proposal targeting that issue document (`Occurrences` section).

These records are sidecar proposals, **not** automatic commits, merges or live
corpus mutations. Dispatch reads only committed blobs at the pinned base, so
proposed appends and unmerged corpus or decision-rule edits change nothing
until materialized into the corpus files, `INDEX.md` is regenerated by the
repository's own documentation tooling, and the change lands through ordinary
code review. Orbit ships no subcommand or script that generates `INDEX.md`.
