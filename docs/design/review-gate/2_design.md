---
title: Review Gate — Design
owner: codex
created_date: 2026-09-21
updated_date: 2027-01-02
last_validated: 2026-11-27
status: Implemented
feature: review-gate
doc_role: design
type: design
summary: Shipped review contract (before_pr deprecated but honoured; off/before_landing recommended) with captured policy, exact-head enforcement, lineage budgets and delivery coverage; the selective before-landing rules that shipped default off were removed.
tags: [review-gate, review-policy, automation, delivery, operations]
paths: ["crates/orbit-config/src/operation/**", "crates/orbit-core/src/app/review/**", "crates/orbit-core/src/app/automation/after_landing.rs", "crates/orbit-store/src/repository/review/**", "crates/orbit-automation/src/review/**", "crates/orbit-engine/src/executor/automation/vcs/review_gate.rs", "crates/orbit-engine/src/executor/automation/vcs/review/**", "crates/orbit-store/src/task/artifacts.rs", "crates/orbit-store/src/claim/lifecycle/**", "crates/orbit-config/src/completion_hold.rs", "crates/orbit-engine/src/executor/automation/vcs/delivery/completion_hold.rs"]
related_features: [automation-triggers, activity-job, auditability]
related_artifacts: [ORB-11333, ORB-11528, ORB-11545, ORB-13890, ORB-13896, ORB-13989, ORB-13992, ORB-14192, ORB-14849, ORB-20087, ORB-20099, ORB-22808, ORB-23322, ORB-34688, ORB-34907, ORB-43331]
---

# Review Gate — Design [ORB-11333]

This file describes what shipped. A preference edit grants
no authority and changes no schedule; a verdict grants no merge permission.
§1.1 records the shipped staged deprecation of before-PR review [ORB-20099];
§3.3 records the selective before-landing rules [ORB-20087], which shipped
default off and were removed on 2026-11-08 [ORB-22808].

## 1. Preferences: three timings [ORB-13992] [ORB-14849]

Automatic review runs at up to three timings. Before-PR review (deprecated but
honoured) and before-landing review are the two values of the `config.toml`
key `review.timing` besides `off`; after-landing review is the
`delivery-code-review` auto-task's own `enabled` flag. Config preferences
resolve **built-in → global → workspace**, each with its winning layer
recorded. An unknown key warns and is ignored; an out-of-range or otherwise
invalid value for a known key fails config load.

| Key | Values (default) |
| --- | --- |
| `review.timing` | `off` or `before_landing` (recommended), or deprecated `before_pr` (`off`) |
| `review.before_landing_hosts` | machine ids (`[]` by default; entries are `hm_…`; owner policy for claimed leaves) |
| `review.minutes` | 1..=1440 (30): wall-clock limit for one candidate's review |
| `workflow.purpose_crews.review` | crew name or weighted pool |
| `workflow.purpose_crews.pre_landing_review` | crew name or weighted pool for before-PR and before-landing review; unset falls back to `workflow.purpose_crews.review` |

`review.timing = "before_pr"` holds PR creation for a fresh reviewer (§3).
`before_landing` opens the PR first and reviews it while hosted CI
runs, so a clean review costs about max(review, CI) of wall time instead of
review + CI; the PR lands only at the head that review settled (§3.2). Both
need a configured reviewer: `workflow.purpose_crews.pre_landing_review`, which
resolves on its own, else `workflow.purpose_crews.review` when that key is
unset or `[]`. Admission escalates `review_crew_unconfigured` until one of
them names a crew. Both timings share `review.minutes`, and each candidate
gets one review (§5).

There is one review layer before landing, so `review.timing` selects at most
one of them. The retired `review.before_pr` and `review.before_landing` booleans
and `operation.review_policy` are not translated. An enabled one
(`review.before_pr = true`, `review.before_landing = true`, or
`operation.review_policy = "before-pr"`) fails config load unless the same file
sets `review.timing`: to `before_pr` or `before_landing` for the before-PR
spellings, and to `before_landing` for `review.before_landing = true`. A retired
boolean set to `false`, or an enabled one that `review.timing` already
satisfies, is an unknown setting that load ignores. After-landing review is
independent of either and may run beside them.

An owner can use `review.before_landing_hosts` to turn before-landing review
on for claimed leaves from selected machines while leaving the owner's own
deliveries and unlisted machines unaffected. It is owner-side delivery
policy, not machine authentication; it is redundant when
`review.timing` is already `before_landing` and cannot be combined with
`before_pr`. The [configuration reference](../../config/11-review.md#review-and-operation--automatic-review) documents
the list's validation and claim behavior.

After-landing review is carried out by the workspace's shipped
`delivery-code-review` delivery auto-task [ORB-13896], switched with
`orbit auto-task enable|disable delivery-code-review`. While enabled it freezes
landed base-branch deliveries into batches and mints one review task per batch
at its threshold or maximum wait. When `review_crew` is set, each review task the
consumer mints carries that crew; a pool first drops members whose executor
cannot satisfy the task's `os:` tags or whose Muse or Antigravity model was
verified refused on this host within the refusal window [ORB-25562], then draws
one eligible member per mint, preferring one that implemented none of the batch's
deliveries. Unset,
the shipped template names no crew, so each minted task is unassigned and draws
from the complexity pool for its complexity. Changing `review_crew` changes only
future mints, never the
consumer's epoch or its retained debt. The consumer admits only on the machine
that owns the workspace (see [delivery automation
operations](../automation-triggers/references/operations.md)). After-landing review
never affects delivery admission, local or distributed.

`orbit config show` (`review` in `--json`), `orbit doctor` (the `review`
check), the dashboard Config tab and `orbit.drain.probe` render one view of
every switch, each with its source: before-PR on/off with its minutes and
crew, before-landing on/off (sharing them), and after-landing enabled with
when the next batch is due. While the
after-landing consumer is enabled the view adds its health: whether it is
present, whether this host owns it, whether it is wedged on a closed action
or stalled, whether its branch and review crew resolve, its scheduling state,
and when its last batch was minted or covered. Anything short of healthy — the
definition missing, owned by another machine (except on a replica whose
configured owner and registered workspace owner both match
`delivery-code-review`'s resolved owner, where `review` treats the owner-run
review as expected) or by none, wedged, stalled, held
for an operator (`definition_changed` for an edit the evaluator would not adopt
automatically, which the row names; `needs_attention`;
`retry_deadline_expired`), on a branch that does not resolve, or naming a crew
that does not — is an `error`, so `orbit doctor` exits nonzero. So is
before-PR or before-landing review switched on without a resolvable
`review_crew`, or on a workspace whose automatic delivery ships locally (§2).

**Migration.** `operation.review_policy`, `operation.review_minutes` and the
`review.before_pr` and `review.before_landing` booleans are retired. Load does not
translate them, so none of them sets `review.timing` or `review.minutes`. An
enabled retired gate fails load as described above. Every other retired review
spelling is an unknown setting that load ignores with the unknown-key warning:
`operation.review_policy` set to `none` or `after-landing`, `operation.review_minutes`,
`operation.review_crew`, and the booleans set to `false`. Set `review.timing` and
`review.minutes` explicitly. `after-landing` turns no review on: the consumer's
own `enabled` flag (`orbit auto-task enable|disable`) is the only switch. `orbit
auto-task list`/`show` report that flag as `effective_enabled`, which now equals
`enabled`. `orbit doctor --fix-retired-config-keys` removes these review keys and writes
no review replacement value. It refuses an enabled gate that has no
`review.timing` in the same file. It also refuses `operation.review_policy =
"after-landing"`: choose `orbit auto-task enable|disable delivery-code-review`,
then delete that key by hand and rerun the repair. The budget keys
`operation.review_reviewer_starts` and `operation.review_repair_cycles` are
unknown settings [ORB-13989]: one review per candidate counts neither, so a
file that still sets them loads and the generic unknown-key warning names
them. The resolved-policy version is 5; the
review-admission contract remains version 1 and refuses unsupported contract
versions. A snapshot captured before the retirement still carries
`reviewer_starts` or `repair_cycles`; it reads and the values are ignored.

### 1.1 Staged deprecation of before-PR review [ORB-20099] (shipped)

**Shipped.** The owner's 2026-10-29 direction is to deprecate the `before_pr`
review mode first, before selective before-landing review ([ORB-20087]).
[ORB-20099] delivers this prerequisite as a warning-and-migration stage, and
[ORB-20087] consumes it. The old boolean `review.before_pr` was already
deprecated; this stage also deprecates the mode selected by
`review.timing = "before_pr"` or `--review before-pr`. Its effective behavior
stays before-PR: `before_pr` is deprecated but fully honoured, with bounded
warnings naming the deciding key or request and its source.

For new use, recommend `review.timing = "before_landing"` or an explicit
`--review before-landing`. The PR opens first and review overlaps hosted CI;
the existing exact-reviewed-head merge rule and budgets still apply. Keep
`off` as the default and after-landing review independent. Do not enable
selective review in this stage; selective rules were the separate contract in §3.3 ([ORB-20087]), since removed [ORB-22808].

#### Configuration, requests and diagnostics

- New templates, normal examples, recommended choices and ordinary operator
  guidance use `off` or `before_landing`. Mark the before-PR choice deprecated
  in configuration/CLI/tool metadata and any existing-value display; do not
  present it as a peer recommendation for new setups.
- Compatibility readers and explicit legacy requests continue accepting
  `before_pr` and `before-pr` in `review.timing` during this stage, and its
  resolved behavior stays before-PR. The older boolean and `operation.review_policy`
  spellings no longer resolve to it: an enabled one fails load unless the same
  file sets `review.timing`, and every other one is an ignored unknown setting.
  Emit an actionable warning naming the deciding key or run request, its
  physical config layer/source when applicable, and
  the before-landing replacement. Warnings belong in existing diagnostic
  channels and structured metadata, never as extra stdout that corrupts a
  CLI JSON or MCP response. Bound repeated warnings per load/request.
- Distinguish read compatibility from recommended choices without making
  command help, registered schemas and actual parsing contradict each other.
  A client that still sends the old value gets the same audited operation
  and the deprecation diagnostic; do not silently reinterpret its request.
- `orbit config show`, doctor and review diagnostics retain their existing
  fields and show the legacy mode's actual effective value, provenance and
  warning. Deprecation alone is not an unhealthy review gate and must not
  make doctor fail; genuine missing crews, conflicting layers or unsupported
  local routes retain their existing errors.
- Ordinary saves, alias normalization, init/refresh of user-authored config
  and `doctor --fix-retired-config-keys` must not migrate the review timing
  as a side effect. Keep a legacy policy's canonical `before_pr` spelling
  while merely normalizing its syntax; that preserves its semantics and
  readability by long-lived older clients.

#### Explicit migration in `config.toml`

An operator intentionally changes the deciding physical configuration layer
using the existing audited config writer. For example, replace:

```toml
[review]
timing = "before_pr"
```

with:

```toml
[review]
timing = "before_landing"
```

The existing `orbit config set review.timing before_landing` is the normal
workspace migration. Inspect the effective source first and use the existing
scope/selector mechanism for a global or another workspace's setting. Show
the before/after timing and source; preserve review minutes, crews,
validation requirements, host evidence, overrides and unrelated settings.
A workspace override must not be mistaken for a migration of the global
setting it masks. No bulk cross-host rewrite or live migration is authorized
by filing or implementing the deprecation task.

This deliberately changes when new runs publish their PR; it is an operator
policy decision, not an equivalence-preserving alias rewrite. It affects only
future independent admissions. Do not turn any legacy `before_pr` into
`off`, change required checks or infer merge authority during migration.

#### Preserve admitted work and review evidence

An existing delivery run, drain, parent-authorized child, claim, resume,
recovery or source-repair continuation keeps its captured timing, reviewer
contract and consumed lineage budget. A child of an old before-PR admission
still inherits before-PR review even after configuration migration. A
before-PR review already admitted still finishes before publication, and
completion/re-review still enforces the heads and evidence that its captured
contract requires. Rejected, timed-out and evidence-held work remains in its
existing recovery state; the warning cannot waive or restart its review.

Retain `ReviewTiming::BeforePr`, its serialized spelling and all required
historical execution/settlement handlers. Existing admission snapshots,
policy digests, claim/handoff receipts, manifests, certificates, findings,
validation records, preserved reviewer repairs and consumption/accounting
records remain readable and unchanged. A before-PR certificate is never
renamed into a before-landing certificate. Existing exact-tree and clean
rebase coverage rules continue using the evidence's actual timing and
identity; migration creates neither a certificate nor new coverage.

Preserve owner/follower and long-lived CLI/MCP behavior through a mixed-build
deployment. Do not bump persisted versions solely to add warnings, rewrite
old snapshots or make new readers emit data that old active clients silently
misread. Any unavoidable incompatible schema change must negotiate or
refuse before state is changed. Filing this task does not authorize an
upgrade, release or changing host configuration.

#### Verification, ordering and later removal

The prerequisite is complete when supported compatibility inputs retain
their review semantics with visible deprecation diagnostics, new guidance
points to before-landing, an explicit scoped config migration is documented,
and public-path fixtures/manual QA establish preservation of existing runs
and evidence. Include old/new config layering, canonical/alias/boolean/run
request forms, JSON/MCP diagnostics, unrelated config writes, fresh versus
inherited admission after migration, interrupted review and held recovery,
mixed owner/follower builds, certificate/coverage readback, and rollback.
Use existing fixtures and repository test-admission rules; unavailable live
validation remains a named limitation, not a pass or a reason to erase state.

Then [ORB-20087] implements selective rules solely for the before-landing
gate, with the deprecated before-PR compatibility behavior fenced off rather
than extended. Its operator must migrate any effective legacy before-PR
policy before enabling selective mode. The selective implementation does
not need a before-PR trigger mode, symbol trigger or a new migration framework.

Removing the accepted configuration/request value or legacy execution
branches is later, separately scoped work. It needs an explicit compatibility
window and a read-only inventory of active/resumable runs and retained
historical evidence; elapsed time alone is not proof that deleting handlers
is safe. Refuse future unsupported input with a migration remedy rather
than silently dropping review. Never delete old evidence to make removal
possible. No release date or internal-handler deletion is required for this
deprecation task or for [ORB-20087].

## 2. Captured timing

Review timing is captured once per delivery run and never re-read. Every
submission in the delivery family (`workspace_auto_pipeline`,
`task_auto_pipeline`, `task_gate_pipeline`, `task_pr_pipeline`,
`task_local_pipeline`) carries a versioned `review`
snapshot in its immutable input: timing and its source, the reviewer crew
selected from `workflow.purpose_crews.pre_landing_review` (else
`workflow.purpose_crews.review`) and its source, the lineage budget,
the policy version, the owner's `workflow.required_validation_commands`
list, and its `review.baseline_commands` list (§4). A
parent-authorized child inherits its parent's snapshot. The PR leaf applies
its task obligations to that snapshot. Other submissions resolve the
workspace preferences at that moment. A distributed drain
(`workspace_pull_pipeline`) captures the same snapshot, so the `before_pr` it
declares to owners is the value it was submitted with. Ordinary input naming
the reserved `review` key is refused, and a resume keeps its persisted input,
so setting `review.timing` to `off` never weakens a gate that is already
active and switching it on never gates a run already admitted. The captured
timing is `before-pr`, `before-landing` [ORB-14849] or `none`, with the source
of the switch that decided it. A run captured under the retired
`after-landing` policy value reads as not gated.
`review.timing = "before_pr"` is refused at submission for `task_local_pipeline` delivery,
with no exemption: epic assembly was the one caller that gated a combined
candidate later, and it is retired [ORB-12491]. `before_landing` is
refused there the same way, since a local delivery opens no pull request to
review. Readiness and the drain's wave hold such backlog work before dispatch
(`local_route_before_pr`, `local_route_before_landing`), and doctor fails its
`review` check while either switch is on for a workspace that ships locally.

Any delivered task tagged `security-state-review` requires the candidate to
pass review before landing. An owner PR leaf uses the captured layer, or
before-landing review when the captured policy is off. The admission evidence
records the tag as the source. Built-in and mapped review-skip tags cannot
waive it. A local route or a claim without an owner-captured review layer
holds the candidate. A moved head needs its own approval.

## 3. The gate

`task_pr_pipeline` runs the gate after the final base synchronization and
before push/PR creation, as four top-level steps: `review_gate_admit`,
`review` (`agent_review_repair`), `review_gate_settle`, and
`review_validate` (§3.1). One fresh reviewer examines each candidate and
fixes what it finds; there is no second review round [ORB-13989]. With
before-PR review off at capture, or a checked no-diff exemption, the gate reports
`applies: false` and publication proceeds unchanged with no certificate.
Every admission step's output is the `orbit-types` `ReviewGateAdmissionOutput`:
an admitted attempt, a passed budget preflight, or not applicable with its
reason and captured timing. Run state checkpoints it and job templates read
its fields, so its serde shape is a persisted contract. Settlement, the
failure handoff, recovery and interrupted-review preservation parse it once
rather than reading fields by name. Fields added after the gate first shipped
default when absent, so run state recorded before them still settles.

Admission pins the candidate (base and head commits and trees, every
implementation commit with the attribution Git recorded), digests each task's
meaning (title, description, criteria, plan, selectors, tags, relations, type;
never comments, summaries, status, or priority), resolves the configured
review crew on this host inside the run's `allowed_crews`, reserves the
candidate's one review against the lineage ledger, and writes `review-manifest.json` on every
task under the run's authority. An unconfigured, unresolvable, or excluded crew
escalates (`review_crew_unconfigured`, `review_crew_unavailable`,
`review_crew_excluded`); the gate never substitutes the implementer. A
retried admission in the same run resumes its open attempt for the same
candidate and task meaning within the same minutes; a different
candidate, or an attempt another run of the lineage left open, is released
as `incomplete` first (§5). The manifest also carries the owner's
`workflow.required_validation_commands` captured when the delivery was
admitted, and its `review.baseline_commands` (empty when the admission
predates that snapshot). Each required command must appear as a required
passing record in the review; settlement never consults a later mutable
config value. A legacy admission
without this snapshot fails closed and directs the operator to dispatch a
fresh delivery run.

The deterministic gate writes manifests, certificates, settlement comments,
and any fix-driven selector changes as `system`, regardless of the
operator identity that opened the runtime. Run ownership still authorizes
artifact writes; it does not identify their author. Reviewer identity and crew
remain in the manifest and certificate, and `review-report.json` retains the
reviewer agent attribution. Any history generated by a system write uses the
same system actor. Settlement writes a `review_settled` history event carrying
`TaskDecision::ReviewSettlement(RecordedReviewSettlement)` atomically with its
unchanged display comment, on owner-local and claimed-owner publication paths.
The record projects the certificate's gate, attempt, verdict, reviewer, commits,
runtime and findings. It is host-owned metadata, unavailable in public task
update inputs; claimed publication retains the active claim binding. Older
peers omit the optional metadata and keep the comment-only path.

Task facts, reviewer hands and experiment outcomes read typed settlements,
using one centralized legacy-comment decoder for older records. Scoring still
counts the first settlement per attempt, with its original timestamp and gate
for runtime and effort attribution. Publication replay compares gate, attempt
and verdict, including legacy settlements. The certificate artifact remains a
separate recoverable write: replay fills a missing artifact or settlement
without duplicating comments or replacing a later attempt's certificate.
No existing task records are rewritten.

The reviewer is a fresh invocation, with its own instruction, tool allowlist,
and a wall clock set to the deadline the candidate's `review.minutes` allows
this invocation (§5); the activity's 60-minute `wall_clock_timeout_seconds`
applies only when the host does not bound reviews. Its crew comes from the
configured reviewer (§1). A pool prefers a member that did not implement the
work when one is eligible; an explicitly configured single crew is used as
named, even when it is the implementation crew. It runs under the same
sandbox as the implementer, with write access to the worktree. It reads the
manifest, verifies claims against code, fixes concrete defects directly in
the worktree — any path a fix requires, each listed on the finding it fixes
— runs validation, and persists `review-report.json` (schema version 1:
verdict, findings with dispositions, the paths and a `change` description
for each fix, validation records with `passed` / `failed` / `denied` /
`not_run`, the `role` each is evidence of, a stable record `id` and optional
`check` identity, `retired_validation` entries, escalation). It never runs
Git writes, changes task lifecycle, approves, or merges.

The instruction carries the report's exact JSON Schema, and
`orbit.task.artifact` action `put` validates a `review-report.json` on attach,
refusing a mismatch with the offending field named so the reviewer can fix it
while it still runs [ORB-13890]. It also refuses an `expected_failure` record
whose outcome is not `failed`, naming the record's index and command, since
settlement would decide that same contradiction from the record alone
[ORB-26788]. Both the validator and settlement read
through `ReviewReport::parse`, which normalizes benign shape drift that leaves
the meaning unambiguous before it decodes the report. The accepted shapes are
representative, not a closed list. They include a bare-string `disposition`,
enum labels in another case or with `-`/space separators, outcome synonyms
(`pass`, `success`, `fail`, `failure`, `skipped`), a single path string where
a list is expected, a numeric finding or validation `id`, a string
`schema_version`, a missing `schema_version`, `summary` or finding `severity`
(a finding's `title` stands in for an absent `summary`), and `null` for an
optional field or list. A report that still does not match the contract is
refused with the offending field's path named. The attachment check refuses
more: a `schema_version` other than the current contract version, an empty
`attempt_id`, and an `expected_failure` record that did not fail.

The shared review contract reserves the canonical `review-*` artifact
namespace, ignoring ASCII case, for the gate. Core's task update path checks names
after task-path normalization and accepts gate artifacts only from its
trusted system writer; actor labels and tool input cannot grant that authority.
This covers local puts, task updates, CLI and dashboard writes. The exception
is the exact `review-report.json` name: a live reviewer may attach a report
that passes the shared version and attempt validator, with its
revision retained by the store. The owner applies the same rule to a claimed
worker's artifact writes, whatever route reaches it: a worker on the owner's
machine arrives in process, past any broker. A claimed leaf's gate writes its
records on the host-owned worker channel, which tool input cannot select. The
claimed-worker broker uses the same namespace classifier and additionally
requires the running reviewer's admitted attempt for report writes. External
evidence cannot name this reserved namespace.

Admission and settlement retry transient failures (three attempts,
exponential backoff) and the reviewer step retries once; each then gets one
`step_failure_recovery` diagnosis before the run fails. A retried reviewer
continues the same attempt and must verify or revert edits an interrupted
invocation left in the worktree. Decisions are refusals that neither retry
nor recover: a settled `reject` or `incomplete` verdict, a reviewer timeout, an exhausted
budget, an unconfigured, unavailable, or excluded crew, and a local route.
`review_validate` has no retry and no step recovery: its failure is the
review's `reject`. Every such failure is still eligible for the job's final
recovery (one look by `workflow.purpose_crews.final_recovery`) before the failure
handoff runs.

### 3.1 Verdicts, the two-commit shape, and revalidation [ORB-13989]

The candidate the reviewer receives is the implementation commit (or
commits), and the implementation is never amended. Settlement commits
everything the reviewer left uncommitted as one second commit on top of it:

```text
<implementation commit(s)>     authored by the implementer
<type>: <first line of the reviewer summary> [<task id>]…
                               authored orbit[<reviewer model>] <reviewer@orbit.invalid> (default address), Orbit committer

    Repaired findings: F1, F2.
    Changed paths: src/a.rs, docs/b.md.

    Orbit-Task: <task id>
    Orbit-Review-Attempt: <attempt id>
    Orbit-Review-Crew: <reviewer crew>
```

| Verdict | Means | Reviewer commit | Delivery |
| --- | --- | --- | --- |
| `accept` | No defects; every required check passed (or failed only host-verified known-red tests on the pinned base); nothing changed | none | PR opens on the implementation head |
| `accept_with_fixes` | Every finding fixed; required checks passed (or failed only host-verified known-red tests on the pinned base) on the fixed tree | one | `review_validate` reruns owner validation, then the PR opens on the reviewer commit |
| `reject` | A substantive finding stays open (unfixable, out of intent, a non-release `CHANGELOG.md` edit) | kept if made | Substantive findings block; named external checks alone hold for evidence. Both commits stay preserved, no PR |
| `incomplete` | The review could not establish the candidate | kept if made | Named external checks enter an awaiting-evidence hold; a wall-clock timeout permits one automatic requeue per task/implementation tree, then blocks; other escalations block |

Settlement posts one comment on every task in the bundle:

```text
before-PR review settled attempt `<id>`: verdict **accept_with_fixes** (assurance: …).

Findings:
- `F1` [high, fixed] <summary>
  - Changed: <what the reviewer changed> (<paths>)
- `F2` [low, open] <summary>
  - Cited: <paths the finding cites>

<what the verdict means for delivery> Full certificate: `review-gate.json`.
- Reviewer: crew `<crew>` (<provider> / <model>)
- Implementation: `<sha12>` on base `<sha12>` (N commit(s), unchanged by review)
- Reviewer commit: `<sha12>` `review: …` by <author>
- Final candidate: `<sha12>`
- Selectors widened for reviewer-changed paths: …
- Validation on final candidate: … record(s) […], complete: …
- Owner-required checks: <captured commands>
- Not established by this review: <failed diagnostics and their sources>
- Required checks retained from earlier report revisions: <id, command and outcome, with any retirement reason>
- Reviewer runtime: …s of … min
- Escalation: …
```

Only evidence that carries information is written. `Findings:` is omitted
without findings; the `Reviewer commit` line needs a reviewer commit; the
`Final candidate` line appears only when it differs from the implementation;
widened selectors, owner-required checks (omitted when none are configured),
not-established diagnostics, retained checks and an escalation appear only when
present. The `Owner-required checks` line states `missing legacy host contract;
fresh review required` when the certificate has no host check snapshot. Commits
are shortened to 12 characters, and the `review-gate.json` artifact holds the
full certificate [ORB-25129]. The lead line is unchanged, so
`legacy_review_settlement` still decodes it.

A fixed finding names its changed paths on its `Changed:` line. Any other finding that cites paths lists them on a `Cited:` line. The [agent scorecards](../agent-scorecards/2_design.md#53-reviewers) judge a `reject` by whether the next implementation run changed those paths.

With a reviewer commit, settlement returns `reviewer_fixed: true`,
`implementation_head_sha` (the head the reviewer examined), and
`review_fixes`, a `## Review fixes` section listing each fixed finding with
what changed and naming the reviewer commit, and a `## Review validation`
section listing the owner-required commands and each record's raw outcome,
role, rationale, control kind and sources. When a diagnostic failed (§4),
`review_fixes` also carries a `## Review validation limits` section naming
each failed diagnostic and its sources, so the PR never reads as a claim that
the whole workspace passed; when a host-verified known-red required check is
also present, that section states the known-red exception rather than claiming
every required check passed. `pr_open` appends these sections to the PR body,
generated or supplied, before bounding it.

A before-landing review sets `reviewer_fixed` whenever the reviewed head
differs from the head the pull request publishes (the `push` step's recorded
head), whichever attempt committed the change: a second review that only
accepts the commit an earlier, incomplete attempt left still has it validated
and pushed. `implementation_head_sha` is then the published head, so the
ownership check measures from it. The push lease and completion's exact-head
checks are unchanged.

`review_validate` (`candidate_validate`) runs only when `reviewer_fixed` is
true. It first attributes every path changed between
`implementation_head_sha` and the new head to the delivered tasks.
Settlement has already widened the selectors over every repaired path, and
any path still unowned widens the first task's selectors with review
provenance instead of failing ([ORB-13990]). It then reruns
`workflow.required_validation_commands` on the reviewer commit. A failed
command fails the step with no retry and no recovery, and the failure handoff
writes a one-line comment pointing to `orbit run show <run-id> --json` even
though the certificate recorded `accept_with_fixes`: the certificate says
what the reviewer established, and the handoff says why publication stopped.
The typed detail is recorded as a `RecordedReviewFixValidationFailure` history
entry, not as a `reject` verdict in the comment.
### 3.2 Before-landing review of the open PR [ORB-14849]

With `before-landing` captured, the pre-push gate reports `applies: false`
(`review_before_landing`) and push, `pr_open` and promotion run as they do
without review. Between promotion and `complete_pr`, `task_pr_pipeline` runs
the same activities again, while hosted CI runs on the published head:

- `landing_review_gate_admit` (`review_gate_admit` with `before_landing`):
  the same lineage, budget, crew, manifest and host-evidence rules. It
  applies only to a `before-landing` admission, and for a checked no-diff
  exemption it does not apply.
- `landing_review` (`agent_review_repair`): one fresh reviewer, given the
  published head as its candidate; it fixes what it finds as one reviewer
  commit (§3.1).
- `landing_review_gate_settle`: the verdict, certificate and findings
  comment.
- With a reviewer commit, `landing_review_validate` reruns owner validation
  and the ownership check on it, and `landing_push` pushes it to the PR
  branch under a lease on the published head (`lease_remote_sha`): the remote
  branch must still be at that head, and the push is conditional on it, else
  the step fails `push_lease_lost`. One exception: the pull request merged at
  that head (merge or squash) and the repair is still only local. The step
  then pushes the repair to the evidence ref and fails
  `review_repair_after_merge`, and the task is blocked with the operator
  recipe for a follow-up pull request. It does not change the reviewed-head
  rule or the handoff record. The new head restarts hosted CI.

These steps run whatever `completion` is, so a review-only run hands off a
reviewed PR. `complete_pr` receives the settle's head as
`landing_reviewed_head_sha` and merges only that head (§6); after a reviewer
fix that head is also the published one. A later DIRTY rebase of it routes
through the `re_review*` steps exactly as a before-PR review's does.

Every step here is completion-stage. Any outcome other than an approve —
a `reject` or `incomplete` verdict, a reviewer timeout, a lost lease, a
failed revalidation or a settle error — fails the run with the PR open and
unmerged, and the failure handoff keeps the task in `review` with a one-line
comment pointing to `orbit run show <run-id> --json`. The step's typed reason
(`review_gate_blocked`, `review_timeout_incomplete`, `push_lease_lost`, ...)
and decision `landing_review_failure` are recorded in the `pr_failure_handoff`
step output in the run record, not in the comment. `review_repair_after_merge` is the exception to
staying in `review`: the pull request is already merged, and the task is
blocked with the recipe that lands the preserved repair. No outcome closes the PR.
A PR that merged outside Orbit while its review ran [ORB-26599] is the other
exception: settlement reads the forge, and the settle comment names the merge
commit and says the verdict no longer gates anything. For a `reject` or
`incomplete` verdict it also names any unpushed reviewer commit by sha and
review worktree. The refusal omits the pending-decision text, so the run is not
held for a decision; the failure handoff pushes no reviewer commit, its comment
says the PR already merged, and external-merge settlement then moves the task
to `done`. An `accept_with_fixes` reviewer commit is not stranded by the
comment [ORB-26606]: the settle comment defers to the push step, which follows the
`review_repair_after_merge` exception above whether the head branch survives
or was deleted [ORB-26611]: it tries to preserve the repair and blocks the task with a
follow-up recipe. If both preservation refs fail, the recipe reports that the
repair remains local. An unconfirmed merge with a lost lease also stays local.
One exception to "no push": a reviewer commit that settled `incomplete` is not left in the run's
host-local worktree. Settlement has already committed the reviewer's repair, so
the failure handoff pushes it onto the published head under the same lease as
`landing_push` and records the result as `reviewer_push` in its
`pr_failure_handoff` step output only, not in the comment. It is a preservation push: the commit is neither approved nor
revalidated, hosted CI restarts on it, `complete_pr` does not run and nothing
merges. A lost lease (`push_lease_lost`) is recorded without failing the
handoff, and the commit stays local. A `reject`, a reviewer timeout or a failed
revalidation pushes nothing; uncommitted edits of a timed-out reviewer are not
preserved. In an owner run, because the PR is already published and the task
promoted, an evidence-only `incomplete` first replays its admitted
`host_sandbox_test` requirements on that owner host outside the agent sandbox
(§4). A complete passing replay can establish the review. If evidence is still
missing, it is not held in progress: it ends like any other `incomplete`. Final
recovery still gets one look, as for a failed re-review.

**Required hosted CI still queued [ORB-34688].** Hosted CI can outlast the
review. A macOS job can wait for a runner well past `review.minutes`. A
reviewer that found nothing else names such a job `hosted_ci` evidence. In an
owner run, settlement reads the pull request before it ends the review
`incomplete`. It defers the job when all of these hold:

- the reviewer committed no repair;
- the review has no open finding and no owner question;
- every named gap is `hosted_ci`;
- the review gates landing and covers a single owner task with a pull request;
  a claimed leaf and a multi-task review never defer;
- the forge reports the reviewed head as the pull request's head;
- no required check failed on that head;
- each named job is a required check there, pending or passed;
- each named job has a matching unavailable record: a `required` validation
  record whose command equals the job's command, with outcome `denied` or
  `not_run`.

A job matches a required check by its explicit `hosted_check`, trimmed and
compared with the check's name ignoring ASCII case. Without a `hosted_check`,
the job's name must contain the check's full name as a standalone word: the
name may not continue the check as part of a longer word, or before a matrix
suffix or job, so `ci` answers neither `ci (macos-latest)` nor `ci / build`.
When several checks match, the longest wins. Deferral also needs the remaining
records, with the job's unavailable records excluded, to establish the
candidate. A record no deferred job covers, such as an unrun record on another
OS, stays required and keeps the review `incomplete`.

A deferred job becomes owner-owed evidence. Its check is named in the
certificate's `owner_owed_evidence`, and its unavailable records are excluded
with a note naming the check. The review then settles as an accept on its
other records, with no second attempt.

`complete_pr` merges only that head, and only once every required check has
passed. Each owed job must report an explicit success: branch protection
accepts a skipped or neutral required check, but the review left that job to
run, so such a result keeps `complete_pr` and the owner's landing pass waiting
on the head even when the forge calls it mergeable. A skipped or neutral check
no review owed keeps branch protection's meaning. If the wait budget ends
first, the run holds with `delivery_completion_budget_expired`. The owner's
landing pass then waits on the same head and merges it when the checks pass. A
failed required check records `required_checks_failed` and merges nothing.
Nothing rebases unless the pull request conflicts. [ORB-34907]

A forge that cannot be read, a moved head, a failed check or a job that is not
required keeps the `incomplete` verdict. A claimed leaf keeps its evidence
hold.

**Claimed leaves: the review runs on the leaf.** A claim from an owner with
`review.timing = "before_landing"`, or a caller matching
`review.before_landing_hosts`, captures `before_landing` and the owner's
review contract in its ship contract. A host-list-only match leaves
`before_pr` off. The owner admits only an executor whose
leaf declares the review gate on the PR route (`before_pr_unsupported`
otherwise). `task_claimed_pr_pipeline` runs the same three gate steps after
`pr_open`, under the same crew, budget and host-evidence rules as a claimed
before-PR review. `landing_review_validate` (`claim_validate` with `carry`)
returns the pre-publication validation unchanged unless the reviewer
committed a fix; then the required commands run on the new, still
unpublished head, `landing_push` pushes it under the lease, and
`pin_validation` pins that head. `claim_handoff` carries the settled verdict
as `landing_review_evidence` (disposition `before_landing`). The owner judges
it against the claim's captured timing: a handoff without it, with a
before-PR disposition in its place, or for a head other than the one the
review settled is refused at acceptance (`review_evidence_missing`,
`reviewed_head_mismatch`), and `handoff_land` rechecks the pinned evidence
and merges only the handed-off head, so a claimed PR never lands unreviewed.
The review runs on the leaf because the leaf owns the worktree and the
published branch; an owner-side review before `handoff_land` would have to
fetch the PR head into an owner workspace and push fixes to a branch the
leaf published. An evidence-only leaf review ends `held`: its drain reads the
hold from `landing_review_gate_settle` and releases the claim with that hold.
The owner task stays in progress because handoff has not promoted it, and the
PR stays open and unmerged while the owner supplies the named checks. Other
non-approving leaf reviews fail with the PR open and unmerged; their failure
settlement blocks the task on the owner.

### 3.3 Selective before-landing review [ORB-20087]

> **Removed [ORB-22808].** Selective before-landing review shipped default
> off, was never enabled, and was removed on 2026-11-08. No candidate is
> selected by risk or path; review before landing with `review.timing =
> "before_landing"` or `review.before_landing_hosts`. The four
> `review.selective_before_landing.*` keys were deprecated and ignored until
> 2026-12-08 and are now ordinary unknown settings. The wire and persisted fields stay as ignored
> legacy fields that are never produced: `ReviewAdmission.selective_before_landing`,
> `HandoffReview.selective_receipt`, the gate certificates' `selective_receipt`,
> and the executor's `selective_review` capability (always `false`). The
> policy types stay in the admission schema, so the distributed protocol
> fingerprint is unchanged. The text below is the history of what shipped.

**Shipped (default off).** [ORB-20087] implements this section behind `review.selective_before_landing` (`off` by default); shipping enables no live policy — observe/enforce adoption is a later explicit operator decision. The text below is the shipped contract. The owner's 2026-10-29 direction was to restore
before-landing review selectively using configurable regression-risk and path
rules; [ORB-20087] shipped that contract. Symbol-history triggers are
deferred. This extends this gate; it does not add another reviewer, merge
permission or a second review framework.
The staged before-PR deprecation in §1.1 has shipped and is the prerequisite
for this work. Legacy before-PR inputs and captured runs remain compatibility
obligations, not a new selective timing option.
It gates managed landing, not execution of GitHub Actions on an unreviewed
PR; it does not replace protected environments or the separate credential
isolation required before disabling Copilot workflow-run approval.

#### Configuration in `config.toml`

The following is the workspace configuration an operator may adopt:

```toml
[review]
timing = "off"  # No unconditional before-PR/before-landing layer.
minutes = 30   # Existing budget, reused by selected reviews.

[review.selective_before_landing]
mode = "observe"             # "off" (default), "observe", or "enforce".
risk_threshold = 0.40         # Select when estimated probability is > 0.40.
paths = [".github/workflows/**"]
unknown_risk = "review"       # "review" (default) or explicitly "skip".

# Existing reviewer configuration, needed before mode = "enforce":
[workflow.purpose_crews]
pre_landing_review = ["sol"]  # Example only; use the configured reviewer pool.
```

After observing selection volume, an operator may change only `mode` to
`"enforce"` for future runs. `"observe"` records what would require review
without starting a reviewer or changing the existing delivery decision.
`"off"` preserves today's behavior and performs no selective risk scan.

| Key | Default and validation |
| --- | --- |
| `review.selective_before_landing.mode` | `"off"`; only `off`, `observe`, `enforce` are accepted. |
| `review.selective_before_landing.risk_threshold` | Unset: disable the risk predicate. If set, a finite probability in `[0, 1]`; comparison is strictly `risk > threshold`, so exactly `0.40` does not exceed `0.40`. |
| `review.selective_before_landing.paths` | `[]`: disable the path predicate. An array of valid, positive, repository-relative glob patterns. `*` does not cross `/`; `**` can. Reject empty, absolute, parent-traversing, negated or malformed patterns. |
| `review.selective_before_landing.unknown_risk` | `"review"`; only `review` or `skip`. Applies only when the configured risk predicate has no usable estimate, never to an unreadable path diff. |

At least one predicate must be configured in `observe` or `enforce` mode.
A path-only policy omits `risk_threshold` and does not build a risk model;
a risk-only policy omits `paths`. These preferences use the existing
built-in → global → workspace precedence and expose the winning source for
each field. A workspace `paths = []` replaces, rather than appends to, the
lower-layer list. Malformed or contradictory configuration fails load.

The path in the example is relative to Orbit's repository root. The
Constellation checkout prefix `codebases/orbit/` is not part of the pattern.
Sensitive paths are workspace policy, never hard-coded in generic Orbit core.

#### Selection and precedence

Predicates combine with **OR**: a path match, any usable task estimate above
the risk threshold, or the configured unknown-risk fallback requires one
before-landing review in `enforce` mode. Record every matching reason, not
just the first one.

- Non-off selective mode requires `review.timing = "off"`. Combining it with
  unconditional `before_landing` fails configuration rather than creating
  two layers. An effective deprecated `before_pr` policy also refuses the
  combination, naming the explicit §1.1 migration; it is never auto-converted.
- Existing `review.before_landing_hosts` matches remain unconditional for
  their claims. Other executors use the selective policy. Observe mode does
  not suppress a review already required by a host match.
- An explicit run `--review` can still strengthen the policy. An explicit
  before-landing request always reviews. A deprecated before-PR request is
  incompatible with active selective before-landing enforcement and is
  refused before dispatch; it cannot relocate or evade a mandatory rule.
- A positive enforced selective decision overrides `skip-review` and custom
  review-skip tags, even inside `workflow.light_delivery_paths`. A negative
  selective decision grants no exemption from any other required layer.
  Checked no-diff deliveries keep their existing no-diff exemption.
- Enforce mode requires a resolvable pre-landing reviewer pool and PR-route
  execution capability before dispatch, even though no diff exists yet.
  Local-only delivery is refused, never silently unreviewed. Observe mode
  requires no reviewer pool but supports PR-route observation only; report
  local-only configuration as unsupported rather than inventing a landing
  point there.

#### Inputs: actual candidate, not declared selectors

Evaluate after final base synchronization at the open PR's pinned head,
before the landing review is admitted. Use the actual complete base/head
diff, never `context_files`, labels, a model's recommendation, the task's
declared risk or the current checkout's changed configuration.

Path evaluation examines both old and new names, including deleted, renamed,
binary, symlink, mode-only and gitlink entries. Normalize Git paths without
following candidate symlinks. A rename away from a protected path still
matches; disabling rename detection must produce the equivalent delete/add
answer. Missing objects, an invalid path or a truncated/unreadable diff is
`selection_unavailable`: enforce mode holds completion with the concrete
reason, even if `unknown_risk = "skip"`. Observe records the gap without
changing delivery. Bound work and retain explicit gap/count metadata rather
than treating an incomplete scan as a non-match.

Risk uses the existing task-riskiness estimator's `diff_lines` basis and
version, with insertions plus deletions from the pinned candidate. Capture
the owner-derived fitted model, history window/cutoff, support and evidence
identity for the delivery, and reuse it for revised heads; unrelated later
history must not change a retry's answer. Do not refit a new risk model or
add symbolic history, crew or coverage inputs for this feature. Missing or
insufficient history, incomplete measurements or an unusable fit is unknown,
not zero; a declared-file fallback is not an actual-diff estimate here.

For a delivery containing several tasks, use each task's attributable
candidate diff and select if any usable probability exceeds the threshold.
Do not sum probabilities or assign the combined diff to every task while
calling it a calibrated task probability. Where shared/partial attribution
cannot yield those task units, record unknown risk and apply its configured
fallback. Path matching always covers the entire delivery. The displayed
percentage estimates a historical recorded-regression outcome; it is not a
claim that this particular patch has a known probability of being wrong.

#### Durable decision and exact-head enforcement

Capture the selective policy and its provenance in the owner-resolved
immutable review admission. Children and resumes inherit it. Candidate
configuration edits and ordinary agent run input cannot supply or weaken
it. The captured possibility of selection is distinct from an evaluated
`not_required`: `timing = none` alone is no longer proof that an enforce-mode
run can merge. Pending or absent selection evidence holds completion.

System code persists a versioned selection receipt containing:

- Workspace, run/lineage and task units; policy digest/source; mode and
  predicate configuration; base/head commits and trees; evaluator version.
- Risk basis, measured sizes, model/history identity and support, each
  usable probability or unknown reason; matching paths and patterns with
  bounded summaries and complete reproducible input identities.
- `required`, `not_required` or `unavailable`; all reasons, unknown fallback,
  and any stronger host/run policy. Observe additionally records the
  would-require result separately from actual enforced review mode.

The receipt is host-authored evidence, not an agent response envelope or an
editable task artifact. Surface its bounded explanation through existing
run/task review diagnostics and captured admission views. A skip records a
typed disposition, never a passed review certificate. After-landing coverage
still requires an actual accepted review; observing or skipping creates none.

On a positive decision, reuse §3.2's reviewer, crew resolution, budget,
two-commit repair, validation, verdict and failure/hold behavior. Review runs
alongside hosted CI. Resuming an identical base/head/policy/model reuses the
decision and retained review evidence; it does not invoke another reviewer
merely to re-evaluate a predicate.

Before managed completion, the owner verifies the live PR head against the
selection receipt and, when required, the settled reviewed head. An external
push, auto-fix or rebase invalidates a negative decision and must be
re-evaluated on the new base/head. Once enforcement has selected review in
a delivery lineage, subsequent revisions cannot downgrade that obligation
by shrinking the patch or moving a protected path; the existing candidate
and re-review rules determine fresh evidence requirements. Reviewer fixes
remain under the existing settlement contract, not a recursive extra review
of the reviewer's own repairs. Preserve prior receipts and consumed budget.
An independent delivery starts a new selection lineage; an earlier task
receipt does not impose its selection on that new delivery. Retry and
owner-publication adoption follow the original lineage.

#### Owner/follower compatibility

The owner captures policy and risk-model evidence in a versioned claim
contract. A selective-capable PR leaf evaluates the real candidate and runs
any required review where it owns the worktree, as §3.2 does today. The owner
verifies the receipt's policy/model and actual Git identities and predicate
result before accepting a claimed handoff or landing it. Unavailable Git or
attribution evidence holds it; an agent's claimed non-match is insufficient.

Require an explicit selective-review capability from executors before
admitting enforce-mode work. Older executors must refuse the contract, not
drop the policy into today's `before_landing = false` path. Preserve existing
snapshots and handoffs with the new policy absent as today's off behavior;
new semantics require version negotiation, not reinterpretation of old
`none` dispositions. Cover all local-owner, claimed-leaf, recovery, source
repair and completion/re-review paths that consume captured review state.
Long-lived clients must remain compatible or receive an actionable refusal
before any live migration, consistent with Orbit's upgrade contract.

#### Verification and rollout

The implementation must provide reproducible boundary evidence for config
round trips/invalid values, OR combinations, the exact threshold boundary,
path-only/risk-only/no-rule cases, missing risk, complete-diff failures,
deletion/rename/binary changes, skip-tag precedence, owner/follower parity,
unsupported peers, resume reuse, changed-head rejection/re-evaluation and
unchanged legacy runs. Use existing public-path fixtures and targeted manual
QA; add regression tests only where repository test-admission rules permit.

Start with `observe` to measure the fraction of candidate deliveries each
predicate and their union would select, unknown/unsupported cases, and scan
latency. Report before-landing review costs from comparable existing runs or
as unknown; observation does not spend reviewer calls to manufacture costs
or prove a reduction in regressions. A later explicit operator decision can
enable `enforce`; shipping this feature changes no live setting. Report actual
enforced review modes to existing accounting/forecast consumers separately
from would-review observations. Rollback to `off` affects future admissions
only and preserves active obligations and historical evidence.

Symbol-based triggers, percentages of changes in regression-prone symbols,
new symbol-risk models and their predictive validation remain future work
under [symbol-risk-index](../_archived/symbol-risk-index/2_design.md#ship-gates). This
implementation must neither expose a dormant symbol-trigger key nor depend
on the unshipped symbol-history gates.

## 4. What the validation records establish [ORB-11528] [ORB-11545]

An honest reviewer records more than the checks that had to pass, so each
validation record also carries a `role` saying what it is evidence of, and
`orbit_automation::review::validation_evidence` decides what the set
establishes. Settlement and delivery coverage both read that one function, so
a certificate cannot mean one thing when it is issued and another when it is
spent. It also requires every command in the immutable owner snapshot to be
present as `required` and `passed`, or to be a valid superseded record with
a passing required check of the same effective identity anywhere in the report.
A record's effective
identity is its non-empty `check`, normalized the same way as a command
(whitespace collapsed, leading `NAME=value` words dropped), falling back to its
normalized command. Explicit identities take precedence even when command text
matches.
Without a shared record id, a superseded `cargo test -p x` attempt with
`check: "unit"` is therefore not replaced by a required pass of the identical
command that omits `check`: their effective identities are `unit` and
`cargo test -p x`. Preserve `check: "unit"` on the replacement to link them.
The same refusal applies when only the replacement carries that identity.
An explicit identity equal to the other record's normalized command still
matches; omitting `check` is safe only when that effective identity stays equal.
This also applies to retained obligations across report revisions: an earlier
`not_run` record with command `make ci-fast` and no `check` is satisfied by a
passed record with `check: "make ci-fast"` and a shell-wrapped command, and the
reverse order also matches [ORB-14312]. Command
identity ignores whitespace and leading `NAME=value` assignments, so a required
`TMPDIR="$PWD/.orbit/tmp" make ci-fast` pass establishes host-required
`make ci-fast`. `make ci-fast-extra` and `FOO=1 make other` do not. A
diagnostic, exclusion, negative control, omission, or unrelated pass
cannot satisfy a host-required command. Certificates retain that snapshot;
legacy certificates without it cannot be spent as coverage.

Diagnostic contradictions use the same identity rule. A failed diagnostic
with `check: "unit"` and a required pass of the same command without `check`
are different checks, so command equality alone does not trigger
`CheckContradicted`. The diagnostic must still explain itself and name failure
sources entirely outside the candidate's scope; an in-scope failure remains
invalid regardless of identity.

| `role` | Meaning | Passing requires |
| --- | --- | --- |
| `required` (default) | A check the final candidate must pass | `passed`; `failed`, `denied`, and `not_run` all block |
| `expected_failure` | A negative control — the superseded assertion, the pre-fix reproduction | `failed`; any other outcome contradicts the claim |
| `excluded` | An action outside the authorized scope, deliberately not performed | `not_run` or `denied`; actually running it contradicts the exclusion |
| `superseded` | A diagnostic attempt a required check on the final candidate replaced | a record anywhere in the report that is `required` and `passed` and has the same effective identity: its non-empty `check`, normalized as its `command` is (whitespace collapsed, leading `NAME=value` assignments dropped), otherwise its `command` normalized the same way. An explicit identity can match another record's normalized command. Different effective identities, or a same-identity check that did not pass, are not a replacement |
| `diagnostic` [ORB-14192] | A nonrequired observation of the final candidate, such as a workspace-wide suite beyond the task's checks | `passed` or `failed` as observed (`not_run`/`denied` contradict it: an action never taken is `excluded`). A failed diagnostic lists `sources`, every one outside the candidate's scope, and shares no check with a required pass. A failed check the owner trusts — a captured `workflow.required_validation_commands` or `review.baseline_commands` entry, by the host-command identity rule — is never a diagnostic [ORB-14684]. It supplies no coverage and creates no requirement |

Required passes describe the final candidate, so replacement does not depend on
array position [ORB-14322]. Reviewers should still list superseded attempts
before their replacements so the report reads chronologically. Identity stays
strict: a broader check such as "runtime tests and formatting" cannot replace
"runtime tests", even with an identical command. Coverage or command-superset
claims do not establish a replacement relationship.

A pass can still leave a path unexecuted [ORB-14334]. Inside an agent lane a
test of Orbit's own sandbox cannot apply a nested sandbox, so it prints a
`DEFERRED: …` notice past libtest's output capture and returns. The run still
reports success. The reviewer lists each such line in the record's `deferred`.
A record that passed with a nonblank `deferred` reads as `not_run` wherever a
pass counts: it is no required pass (`validation_incomplete`, naming the
notice), it replaces no superseded attempt, it establishes no host-required
command, and delivery coverage does not count it. The reviewer names the
deferred test as `host_sandbox_test` evidence instead. A result from a host
that executed the path, such as owner fulfilment below, stands in for the
record and clears its notices.

When a passing verdict with no open finding rests on such a record and a
notice is a Bubblewrap deferral (`DEFERRED: agent lane sandbox cannot nest Bubblewrap:`),
settlement itself routes it to the host-owed run [ORB-24656], whether or
not the reviewer named it: it derives a Linux `host_sandbox_test`
requirement for the test the notice names — from a reviewer-named Linux
requirement that runs the record's own package and target with that test as
its filter (on a supported single-package record the adoption accepts the
exact test or a qualified filter ending in `::<test>`, per `gate/owed.rs`;
the general `covers_deferral` reconciliation in `evidence.rs` is stricter
and requires the filter to equal the test literally), else from the record's Cargo
scope: `cargo test -p <package> --test <target> <test>` for an integration
record, or `cargo test -p <package> --lib <test>` for a single-package library
or package-wide record — adds its required `not_run` record, clears the
covered notice and holds as below instead of downgrading the accept to
`validation_incomplete`. When allocating the synthesized requirement's
artifact locator, Orbit reserves both canonical result and derived log paths
against named, rule-owed, and already synthesized requirements [ORB-24665]: if an
independent requirement uses a matching locator or derived-log alias (such as
`evidence/host-sandbox/bubblewrap-<slug>.log.json`), synthesis selects a
disjoint suffixed locator (`...-<suffix>.json`) so that canonical requirement
reservation succeeds without collision. A Bubblewrap notice no such command can name
stays on its record and keeps blocking, as does an `incomplete` report's
uncovered deferral. Older recorded evidence may carry the legacy `DEFERRED: bubblewrap unavailable:` spelling.

Synthesis owes the run only for a deferred test the candidate can reach
[ORB-25096] (`BubblewrapReach`). The rule is conservative: the candidate
reaches every deferred test when it changes any path other than Markdown and
Rust sources under a `tests` directory, any Rust source under `tests/support`,
or a test source whose path mentions a sandbox; it reaches a test when a
changed test source, at the reviewed base or the final candidate, names the
test or mentions `sandbox`, `bwrap` or `bubblewrap`. Shared test support can
affect a sandbox test even when the helper does not mention it. For an
unreached test the notice is cleared with a `not owed` note, a reviewer-named
Linux requirement that covers only that notice leaves `external_evidence` and
its required `not_run` record becomes `excluded`, and no hold is raised. A
workspace `host_evidence` rule owing the same check keeps it owed. The chosen
option was (b) of [ORB-25096] — not owing what the diff cannot reach — rather
than reading hosted check runs into settlement or routing the delivery to a
capable host: a host without user namespaces can never fulfil the hold, and the
candidate does not reach the test, so the review releases it without relying on
a later pull request run. CI scope decides whether such a run executes the test
[ORB-25143] (`scripts/ci-change-scope.sh`, via
`scripts/ci/ci-test-affected.py pull_request_scope`: a docs-only pull request
runs no test job; one confined to `crates/` normally runs tests for the
affected and always-run crates, but runs every test for a member manifest
(`crates/<crate>/Cargo.toml`), a `crates/` path no member owns, or a
selection covering the whole workspace; and any other pull request runs every
test unless a `FILE_READERS`-declared reader selects affected crates),
so no execution is claimed. A diff that touches sandbox code keeps requiring
real execution evidence.

A broader required run can defer the very tests the reviewer names [ORB-17043].
`cargo test -p <crate> --test <target> <module>` passes with a
deferral notice for each of two tests, and each test is its own
`host_sandbox_test` requirement with its own required `not_run` record. A
requirement covers a notice only when its command is admitted as
`cargo test -p <crate> --test <target> <test>`, with the broader run's one
package and one target and a filter equal to the test the notice names
(`<prefix> <test>: <detail>`, for a Bubblewrap, Seatbelt or ps-denied
notice). A multi-package integration run, such as
`cargo test -p <a> -p <b> --test <target> <module>`, also qualifies when the
candidate's workspace layout proves that exactly one selected package owns
that integration target, and the requirement names that package, the target
and a filter equal to the test exactly. Unreadable layouts, missing or
duplicate package selections and ambiguous ownership leave it uncovered. This is the strict `covers_deferral` rule for general host evidence
reconciliation (`evidence.rs`): unlike the synthesis-time adoption above, it
does not accept a qualified filter ending in `::<test>`. A requirement
without a filter, a module filter, another package or
target, or a command outside the grammar covers nothing. The broader run may
also carry `--locked`, `--frozen`, `--offline`, `--no-fail-fast`, `-q` or
`--quiet`, which select no target and change no build. An additional target
selector on this integration record (`--lib`, `--bins`, `--all-targets`,
`--workspace` and the like) or a build option (`--release`, `--features`,
`--profile`, `--target`) leaves its notices uncovered. A single-package
`--lib` record is a separate supported shape, below; combining `--lib` with
`--test` remains uncovered. When every notice on the record is covered, the
review counts as evidence-only, so it holds or
a claimed host replays the requirements. Each passing result clears only the
notice it covers and notes its result and log on the broader record, which
passes once none is left. A replay that skips, defers, runs no test or meets
an unavailable sandbox leaves its notice, and the review holds for that
requirement. A failing replay fails its own record and the broader one. One
uncovered notice keeps the record `not_run`, the review is not evidence-only,
and nothing is replayed. A record that failed keeps its failure.

A single-package library run, `cargo test -p <crate> --lib`, or a
package-wide run, `cargo test -p <crate>` with no target selector, can defer
a library unit test the same way [ORB-24325]. A requirement covers that notice
only when its command is admitted as `cargo test -p <crate> --lib <test>`,
with the same package and a filter equal to the test the notice names. The
required record may carry one positional filter and the non-selecting options
above. A leading repository-owned scheduling wrapper
(`scripts/build-budget.py --` or `./scripts/build-budget.py --`) before
`cargo test` is unwrapped when the required record's scope is read; unknown
wrappers, build-changing flags (`--release`, `--features`, `--profile`,
`--target`), multi-package library or package-wide runs, and other target
selectors (`--bins`, `--all-targets`, `--lib --test`) stay uncovered. A
`--test` requirement does not cover a library or package-wide record, and a
`--lib` requirement does not cover an integration record. A requirement for
a different package or a filter that names only the test's module also covers
nothing. A recognized consolidated scenario row never reaches the library
diagnostic: `evidence.rs` excludes row notices from its uncovered set, so a
row deferred by a package-wide `cargo test -p <crate>` run (which can include
integration scenarios) routes to `unreconciled_scenario_deferral`
(`scenario_row.rs`) instead — naming the enclosing libtest as
`cargo test -p <package> --test <target> <module>::<table>` to run natively
with its `qa-scenario-pass: <row>` marker when the row has one home in the
candidate, or the uncovered command with a fresh-review route when it has
none. See the scenario-row escalation in the
[review-gate runbook](../../runbooks/RB-16-review-gate.md#consolidated-scenario-rows).
When a required library or package-wide record's remaining (non-row) deferral
cannot be safely matched to named evidence, the `unreconciled_library_deferral`
diagnostic identifies the record and uncovered tests and gives a runnable
native command outside the sandbox or a fresh-review route with supported
single-package Cargo records.

The implementer lane follows the same reading [ORB-15287]. An affected-test
gate that exits 0 with only deferral notices is handed off by naming the
gate's validation summary, and the implement step derives the typed
`deferred_sandbox_validation` record from it before commit [ORB-15516]: one
of the owner's validation gates, exit 0, executed tests on the pinned base,
and only notices of these kinds, each backed by its own probe that Orbit runs
in the implementer's lane: Bubblewrap `DEFERRED:` notices with a failing
namespace probe (Linux), Seatbelt `SKIP: sandbox-exec cannot apply a
profile:` notices with a refused apply probe (macOS) [ORB-15409], and, on a
macOS claimed leaf only, `DEFERRED: ps denied:` notices with a refused `ps`
probe [ORB-15587]. A gate that prints several kinds, as a Mac claimed leaf's
broad gate does, needs every kind's probe refused [ORB-15692]. The owner's `candidate_validate`, or a claim's `claim_validate` on its
claim host, replays that gate outside the agent sandbox before delivery and
refuses a replay that defers again (`validation_environment`) or reports no
executed tests. The implementer's own pass stays `not_run`.

A negative control is bound to more than its label [ORB-14192]: an
`expected_failure` record names its `control` kind — `pre_fix` (the
reproduction on the pre-fix tree), `superseded_assertion` or
`counterfactual` (both run on the candidate) — and the `sources` it
exercises, every one inside the candidate's scope. A control run on the
candidate cannot share its check with a required pass there, while a pre-fix
reproduction may: the fix is what makes it pass. The scope is every bundle
task's selectors plus a `file:` selector for every path the implementation and
reviewer commits change, and the certificate records it as
`validation_scope`. A source is a repository-relative path or a `file:`/`dir:`
selector, judged with the shared selector-overlap grammar. A failed required
check therefore cannot become nonblocking by changing only its role or note:
as a control its sources must be the task's own, as a diagnostic they must
not be, and an honest in-scope failure satisfies neither. An unrelated
failure — [ORB-14151]'s workspace run failing only in engine fixtures the task
never touched — is a `diagnostic`, not an `expected_failure`: the bounded task
still passes on its required checks, and nothing imports a workspace-green
requirement into it.

A counterfactual names the files it temporarily mutated in `mutation_target`,
apart from its `sources` [ORB-14616]. The mutated file is usually the
production code the candidate's tests guard, so for a test-only change it is
always outside the scope: [ORB-14521]'s reviewer proved a repaired test by
deleting a conjunct from an untouched production file, and naming that file
in `sources` settled a correct candidate `incomplete`. `sources` still names
the candidate's checks that rejected the mutation, every one inside the
scope. A mutation target may lie anywhere in the repository, but settlement
confirms each one came back byte-identical: it compares the target's path
between the reviewed and the final candidate with rename detection off
[ORB-14632], so a target left modified, deleted or moved away is caught
however the reviewer commit records it. A target left changed settles
`incomplete` with `validation_contradicted` naming the file, whatever the
verdict claimed. A target that is not a repository-relative path (absolute,
home-relative, climbing out of the repository, inside `.git`, or a `dir:` or
`symbol:` selector) cannot be compared and is refused as
`validation_unevidenced`, never passed for want of a match.
A control on a file the review's own repair changed cannot come back to the
reviewed bytes, and the repair commit captures whatever the control left
there [ORB-16447]. The record declares that target's repaired state in
`repaired_blob`: the target's path mapped to the `git hash-object` blob the
reviewer took after its repair and before the control. Settlement accepts
such a target only when a `repaired` finding lists it, the attempt's own
repair commit (the final candidate) changed it, and the final candidate
carries exactly the declared blob. A target with no declared blob, one no
repaired finding lists, or one whose final blob differs from the declaration
(a partial restore) settles `incomplete` with `validation_contradicted`. A
declared blob the final candidate does not carry is refused even when the
target is otherwise unchanged. A repair commit the host did not record for
the attempt never reaches the verdict: settlement refuses a candidate whose
head is not the attempt's own repair as `candidate_changed`.
Coverage does not re-judge mutation targets: a certificate that passed
settlement had them restored.

A defect in a record's shape rather than in what its checks observed — a
missing `note`, `control` or `sources`, a source outside the scope such as
an old-shape counterfactual's mutated file, or a mutation target that is not
a repository-relative path, or a diagnostic recorded `not_run` — goes back to the reviewer once
before the verdict settles [ORB-14616]. A `not_run` diagnostic is a skipped check
under the wrong role [ORB-15083], and the correction names the fix for its
class: a `workflow.required_validation_commands` entry is run and recorded
`required` (`excluded` never establishes one); a `review.baseline_commands`
entry is recorded `excluded` or omitted; any other command, such as policy-required
local Rust CodeQL, is run or named in `external_evidence` for the owner to
fulfil, and is never recorded `excluded`, which would drop the coverage. The
validator cannot tell an unlisted policy check from an optional one, so that
rule is contract text only. A report that still carries the `not_run`
diagnostic after the correction settles `incomplete` with
`validation_contradicted`; a denied diagnostic or a control that never ran
is a role contradiction as well, and the reviewer cannot correct it. When the reviewer step returns
successfully, the engine asks the host (`RuntimeHost::review_report_correction`)
to judge the attached report as settlement would, over the scope settlement
would derive (the task selectors plus the implementation's paths and the
reviewer's uncommitted ones), without committing or settling anything. Only a
passing verdict whose first defect is one of those shape defects is returned.
The engine then dispatches the reviewer once more in the same step, attempt
and lineage, with the typed defect as its `report_correction` input; the
reviewer corrects the report and puts it again, and settlement judges
whatever it then says. Both invocations are charged to the attempt, and no
minutes left means no correction. A required check that failed, a diagnostic
inside the scope, or a mutation target left changed are observations, not
shapes, and go straight to settlement.

Report revisions are retained [ORB-14192]. Every time a `review-report.json`
is attached, the artifact store parses it and appends its attempt, digest,
verdict and validation records to `review-report-history.json` under the task
lock, in the same manifest write that replaces the report, so no accepted
revision can disappear before settlement, across a host restart, or through
a same-attempt retry; re-attaching identical bytes adds nothing. A claimed
reviewer's report reaches the owner as claim evidence, and that commit
appends the revision the same way. Only the store writes that artifact. It holds 64 revisions per task: the oldest
revision of another attempt makes room, and one attempt that fills it is
refused rather than losing its own history. Settlement reads every bundle
task's history for the attempt (an unreadable one is `incomplete`), and every
`required` record an earlier revision made stays an obligation: the final
records must name the same check as `required` (and pass) or `superseded`
(and be replaced), or as `excluded` when the retained record never ran.
Omitting it, or relabeling it `diagnostic` or `expected_failure`, is
`validation_incomplete` — [ORB-14191]'s replacement report that silently
dropped a failed required CodeQL run settles `incomplete`. Retained records
the final report does not repeat verbatim are kept on the certificate as
`retained_obligations` with their report digest and observation time. The
obligations are only what reports recorded; the gate never infers
requirements from free-form repository instructions.

Required records carry a non-empty stable `id` from their first submission
across revisions [ORB-14370]. The report put refuses a report whose required
records lack ids, naming each with a free id to give it, or whose distinct
records reuse an id. Deploy and land are not atomic, so a reviewer still
following the instructions from before ids resubmits with the named ids in
the same attempt; its earlier id-less revisions are matched by command
identity. One `superseded` attempt and its required replacement may share an id. Matching
an earlier record by command text could not converge: reviewers legitimately
rename, rewrap and concretise commands between revisions, and seven correct
candidates in one shift settled `incomplete` that way ([ORB-14360] recorded the
prose name "focused CLI reference invocation verification" `not_run`, then
`python3 .orbit/tmp/verify-reference-examples.py` `passed`; [ORB-14260] replaced
a `<workspace>` placeholder with the absolute path). The reviewer gives each
`required` record an id such as `V1` when it first files it. An earlier
required record with an id is accounted for by that id alone, never by
command text: a later record carrying the id as `required` or `superseded`
(whose replacing required pass may share the id), or as `excluded` when the
earlier record never ran, holds the check's current command and outcome. A
check that no longer applies may instead be retired in the report's
`retired_validation` list as `{id, reason}`, restated in every later revision;
a retirement needs a non-empty reason and never clears a record that failed,
which must be rerun under its id. The artifact store applies the same rule when
a report is attached, against the attempt's retained revisions under the task
lock: a revision that omits an earlier id, carries it only as `diagnostic` or
`expected_failure`, or retires it improperly is refused with the record's id,
command and outcome named, so the reviewer corrects the report in-session
instead of the gap surfacing at settlement, when nobody can fix it. The
refused bytes neither replace the report nor enter the history. A claimed
reviewer's put reaches the owner as a live worker update and is refused the
same way. The evidence or failure a claim settles runs after the reviewer
stopped, so it retains the revision instead of discarding the rest of the
evidence. The history marks whether its record ids were checked while the
reviewer could still correct the report. Settlement checks an unchecked
post-session revision before accepting it: a new report still needs distinct
required record ids and must account for earlier ids. A revision already
stored before this marker existed stays on the legacy command-identity rules.
The certificate keeps `retired_validation`, coverage re-derives the
rule from it, and the verdict comment shows each retained record's id with its
retirement reason. Records and certificates written without ids keep the
command-identity rules above unchanged, so they settle and spend exactly as
they did before.

At least one `required` record must have passed — or kept its failed outcome
under a host-verified `known_red` entry bound to the certificate's base and
final candidate — so a set of controls and exclusions alone is never coverage.
Every role other than `required` must carry a `note`; an unexplained
reclassification is refused rather than trusted. A record written before this
contract carries no role and is read as a required check, so older evidence
keeps its conservative meaning. The certificate keeps every raw observation
with its classification — a superseded, known-red or diagnostic failure is
preserved, never erased — and the verdict comment, task review projection
(`validation_limitations`, `retained_obligations`, `validation_scope`) and PR
body disclose the breakdown, any known-red exception and what the review did
not establish. `validation_complete` means every required check passed (or
failed only host-verified known-red tests on the pinned base, its raw record
kept `failed`) and every other record is consistent with its role; failed
diagnostics stay failed and are outside what it asserts. A denied required check keeps its own `validation_unavailable`
reason: the runner refused, which is neither a defect in the candidate nor
evidence about it.

A failed required check whose failures lie outside the candidate's scope may
also be the pinned base's own: the integration branch has no merge gates
[ORB-14434]. The reviewer then attaches a `baseline` claim to the failed
`required` record (the `base_commit` it reran the check on, which must be the
manifest's `base.commit`, the `outcome` there and the shared `failures`), with
`sources` outside the scope. Settlement never runs the reviewer's command
text on the host. It reruns a matching `workflow.required_validation_commands`
or `review.baseline_commands` entry on the final candidate and, through the
same per-base cache delivery validation uses, on the base. A full result
already cached for that exact base is read without a run. Otherwise, when the
candidate run reported a selection and every failure it printed is a test, the
base replays only those tests and the ones the claim names, by handing the
selection back with `failing_tests` [ORB-15328]; that replay must execute a
counted test. Other failures replay the whole selection. The evidence records
the path as `base_replay` (`cached_failure_set`, `failing_tests`,
`full_selection`). It believes the claim only when a full replay matches the
exit status and timeout outcome (a failing-tests replay must fail without
timing out), every claimed failure appears in the base output, and the
candidate's failed tests and located errors are a subset of the base's.

Each claim's host runs get `review.minutes` of wall clock, the last quarter
reserved for the base replay [ORB-15328]. The candidate rerun is stopped
before the reserve (and still at the 45-minute validation timeout), and the
base gets at least the reserve. A rerun stopped at the reserve is a cut: the
failures it printed are still replayed on the base, and when the base shares
all of them the review settles `incomplete` (`baseline_cut`) naming the cut
and those failures. A cut run that printed no replayable failure attributes
none and settles the same way; one the base does not share is the candidate's
as below. A base replay stopped at its deadline is inconclusive and is not
cached [ORB-15350], so a shortened review budget cannot poison later replays
or full-allowance delivery validation; a retry with a longer budget can still
complete and attribute shared failures to the base. When every failed required check
is confirmed, no finding is open, no external evidence is pending, and the
records are consistent once those checks count as passed, the certificate
records the holds in `baseline_red`. The step then fails typed
`[baseline_red]`, so the failure handoff keeps the candidate and holds the
task under `baseline_red_hold` until the base passes. The certificate's
verdict stays what the reviewer reported and is never coverage. A
confirmed check whose candidate failures are known red is not held
[ORB-15546]. By the rule required validation applies [ORB-15375], the
candidate run names at least one failure, every one a failed test the base
fails too, without timing out, being stopped by the supervisor, or deferring
a sandbox-confined path. A candidate stopped by a signal or output-capture
limit remains inconclusive before any base replay: partial output cannot
establish all of its failures. Under
the same conditions as a hold, the review settles `accept`
(`accept_with_fixes` over a repair). The record keeps its `failed` outcome;
the certificate's `known_red` records the command, record id, base, final
candidate, run and tests, and coverage (`validation_evidence`) counts a
failed required record only through an entry bound to the certificate's
own base and final candidate. Each task's history gets the
`known_red_validation` event whose typed decision `pr_open` reads. One held
check anywhere in the review still holds it. A candidate
that adds failures keeps its verdict (`baseline_exceeded`). Once the host
refutes the claim, its run on the final candidate decides the check
[ORB-15122]. A pass there, with no open finding and no pending external
evidence, counts the record as passed on the host's run, recorded in the
certificate's `host_overrides`, and a review whose claims all resolve that
way settles `accept` (`accept_with_fixes` over a repair). A pass whose
validation summary shows no counted test ran is not evidence. A failure
there while the base passes a comparable run is the candidate's own and
settles `reject` (`baseline_refuted`). Any other claim the host contradicts
or cannot check, including a pass under an open finding, settles
`incomplete` (`baseline_claim_refused`). A base run that is not comparable
with the candidate's (it tested another selection, or passed without
executing a counted test) neither refutes nor confirms the claim and
settles `incomplete` (`baseline_not_comparable`) [ORB-15131]. Every outcome
but the host pass blocks as before.

Listing a command in `review.baseline_commands` also makes it binding
[ORB-14684]. A failed record of a trusted command (a captured
`workflow.required_validation_commands` or `review.baseline_commands`
entry, matched like the host-required checks) can no longer be filed as a
`diagnostic` on the reviewer's own sources: it passes, or it stays a failed
`required` record whose baseline claim settlement reproduces on the pinned
base, or the review settles `incomplete` with a reason naming the command.
A command the owner does not list stays a legitimate diagnostic. Both lists
come from the run's admission snapshot (§2), the claim contract for a
claimed leaf, so the commands settlement reruns are exactly the commands a
failed diagnostic may not name. The certificate records the baseline list
in `baseline_commands`, coverage re-derives the rule from it, and an owner
accepts a claimed handoff only when that list equals the one the claim
captured. A certificate or admission written before the snapshot reads as
an empty list, so it is judged exactly as when it was issued.

The contract version stays 1: a record carrying no role decides exactly as it
did before, so older role-less evidence is not reinterpreted. A superseded
attempt requires a required pass that names the same check, in either report
order; a certificate that treated an unrelated pass as a replacement becomes
incomplete when coverage re-reads the records. Coverage re-derives the rules
over the certificate's own `validation_scope` and `retained_obligations`, so
an `expected_failure` without `control` and in-scope `sources`, or a failed
diagnostic judged with no recorded scope, is no coverage: certificates issued
before [ORB-14192] that relied on a note-only expected failure stay uncovered
and are re-established by a fresh review. Candidates already refused under the
old rule recover through a fresh run, not by editing stored evidence.

Settlement rechecks the checked-out head against the admitted candidate,
reads every bundle task's report with its artifact provenance — reports that
predate the attempt are ignored, the rest merge into the most severe verdict
with every distinct finding and validation record — (none, a wrong attempt,
another contract version, or an unreadable report is `incomplete`), commits every
uncommitted change as the one reviewer commit (§3.1) authored
`orbit[<reviewer model>] <reviewer@orbit.invalid>` by default (`commit.reviewer_email` overrides the address, see [workflow identities](../../config/12-delivery.md#identities); the [commit-message standard](../../config/12-delivery.md#the-commit-message-standard))
with the Orbit committer and the `Orbit-Review-Attempt` and `Orbit-Review-Crew` trailers, widens the
tasks' selectors with an exact `file:` entry for every repaired path they do
not cover, declared in a finding or not, with one `context_files_widened`
history entry (step `review`), and cross-checks the claim. The reviewer may
change any path the repair requires ([ORB-13990]). An accept with open
findings, a claimed fix that changed nothing, a claimed clean accept that
changed the tree, validation records that do not establish the candidate
(§4), or any task-meaning change other than selectors added through the task
API downgrades the verdict to `incomplete` with the reason recorded.
Verdicts are `accept` (`independent_review`), `accept_with_fixes`
(`independent_review_with_self_authored_repairs`; the fixes were validated,
not independently reviewed), `reject`, and `incomplete`. Certificates and
reports written before [ORB-13989] used `passed_without_repairs`,
`passed_with_repairs`, and `changes_required`; they read as the new labels,
and their retired `repair_cycles` and `rework_requested` fields are ignored.
The certificate (`review-gate.json`, recorded immutably in the host store and
indexed by final candidate tree when passed) binds verdict, reviewer
identity, base, reviewed and final candidate, implementation and reviewer
commits, findings, validation, consumed budget, and escalation. Settlement is
idempotent: a replay reconciles the recorded certificate.

Settlement persists in order — reviewer commit, ledger charge, certificate,
then each task's `review-gate.json` and verdict comment — and a replay
resumes from whichever step last persisted. A head one commit past the
admitted candidate is adopted as the attempt's reviewer commit only when that commit
has the candidate as its sole parent, carries this attempt's trailer, and has
the reviewer author and Orbit committer; its paths are judged and widened as
they were before the commit. A ledger that settled
without a certificate is re-judged against the ledger as it stood before its
own charge, with the reviewer runtime it recorded. The certificate is issued only
when that judgement reproduces the recorded verdict; otherwise the replay
refuses with `settlement_diverged`. Nothing is committed
or charged twice. A recorded certificate is restored onto every bundle task
that lacks it before the replay reports its verdict. A pass still refuses
task-meaning or head drift first.

An accept returns `reviewed_head_sha` / `reviewed_base_sha`; `pr_open`
refuses (`review_gate_stale`, phase `stale-review-gate`) when the checked-out
head or pinned base differ. `reject` and `incomplete` refuse the step. The
failure handoff — for any failure of `review_gate_admit`, `review`,
`review_gate_settle`, or `review_validate` — releases the attempt if it has
no verdict yet (§5), commits leftover reviewer work under the reviewer
identity (`partial_repair_commit`), leaves the implementation and reviewer
commits as they are, pushes the candidate branch, and opens no PR.
Substantive failures block with `review_gate_escalation`. When `review_validate`
fails, that same task update also appends `review_fix_validation_failed` [ORB-24353]: its
JSON note is a version-1 `RecordedReviewFixValidationFailure` containing the run,
optional admitted attempt and preserved candidate commit. Existing status notes
and escalation comments are unchanged. For failed-fix scoring, agents read only
the typed `review_fix_validation_failed` history event; the expired comment-only
compatibility decoder (`compat-until: 2026-12-13`) has been removed [ORB-40898],
so display comments and quoted escalation text have no effect. Failure attribution
still uses the nearest earlier settled review; the recorded attempt is provenance
and does not change that policy.

A reviewer wall-clock
failure permits one automatic requeue per task and implementation tree,
recording `review_timeout_incomplete`, `candidate_tree` and
`implementation_tree` in durable task history. The implementation tree is the
candidate head's tree after stepping back over the gate's own partial-repair
commits, so the reviewer's partial work never renews the allowance. Another
timeout on that tree blocks with `review_timeout_requeue_exhausted` and the
exhausted bound in its reason. The bound has no time window and survives fresh
run lineages, rewritten commits, reviewer partial repairs, and changing then
restoring the tree. An implementer change to the tree has its own allowance.
History rows written before `implementation_tree` was recorded are matched on
their `candidate_tree`.
The handoff does not retry the reviewer within the failing step. The partial
report stays attached. Within the same lineage, admission resumes the latest
released attempt for the same candidate and task meaning with the remaining
budget; a fresh drain run starts a new lineage with its captured budget. A
newly admitted candidate receives the earlier report in the manifest's
`previous_report`, as advisory context requiring revalidation. Finalization
preserves the timeout requeue or exhausted-bound block.

For a single-task delivery, an otherwise complete nonpassing report may name
`external_evidence`: a list
of `{kind, name, command, artifact}` requirements, where `kind` is `hosted_ci`,
`native_os`, `codeql`, or `host_sandbox_test`. A `host_sandbox_test` also
names the `os` it needs (`linux` or `macos`); its result counts only with that
`os`, and settlement refuses one without it. Each exact command must have an unavailable required
record (`not_run` or `denied`). All missing checks must be named, all other
validation must be consistent, and no substantive finding may remain open.
The typed requirements classify the hold even when an older reviewer spelled
its evidence-only verdict `changes_required` / `reject`; the certificate retains
that reported verdict and never qualifies as passing coverage. Open defects,
failed checks, dropped earlier obligations, and host-detected candidate or
meaning drift never enter this hold.

Settlement retains its nonpassing certificate and writes
`review-evidence-hold.json`, pinning the attempt, candidate revision, task
meaning, and requirements. Settlement records `review_awaiting_evidence` and
ends the run `held`; no failure handoff runs. Run finalization preserves this
decision. Admission refuses to continue while the matching hold has missing
evidence; that refusal reaches the failure handoff, which keeps the task in
progress and its candidate recoverable, and holds publication.
Requirement result paths and their automatically derived log paths must all
be distinct after normalization. For example, `evidence/x.json` reserves
`evidence/x.log.json` for its log, and `evidence/x` reserves that same log
path. Conflicting requirements are refused before checks run, including
when an older persisted hold is replayed; use distinct paths when requesting
the checks again.
For each requirement, an accepted writer (below) attaches its result at its
named artifact path, plus the separately referenced nonempty log artifact. An
operator attaches both with `orbit task artifact put`:

```json
{"schema_version":1,"attempt_id":"<held attempt>",
 "candidate":{"commit":"<held commit>","tree":"<held tree>"},
 "kind":"hosted_ci","name":"Windows CI job","command":"<exact command>",
 "outcome":"passed","log_artifact":"evidence/windows-log.json"}
```

Evidence counts only from the writer class Orbit stamps on the artifact's
manifest entry (`writer`) from the write path, never from `created_by` or
tool input. The result and its log must both come from a class accepted for
the requirement's kind:

| Kind | Accepted writers |
| --- | --- |
| `hosted_ci` | `operator` |
| `native_os` | `operator` |
| `codeql` | `operator`, or `system` (owner fulfilment, below) |
| `host_sandbox_test` | `operator`, `system` (Linux owner fulfilment or owner landing settlement, below), or the claimed host's own settlement (below) |

An `operator` write is a human actor on the bare CLI or the dashboard with no
agent identity, whose process declares no agent envelope or managed run. A
`system` write is Orbit's own deterministic machinery. An agent's
`orbit.task.artifact` action `put`, a claimed worker's evidence, and an artifact stored
before writer classes have no class and never count. So the agent whose
candidate is held cannot satisfy the check that holds it, including an
implementer that attached a result for its own tree before review. The rule
holds everywhere evidence is read: hold release, the admission manifest's
`satisfied_external_evidence`, evidence carried across a rebase, and
settlement. An agent that re-puts an accepted result replaces its writer, so
the result stops counting.

Evidence identity is kind, exact command and candidate tree, plus the host OS
when the requirement names one: the result must then name that same OS, and a
result with no OS or another one does not count. Attempt, commit,
display name and artifact path are provenance or locators, so a new commit on
the same tree does not expire a passing result. Evidence for another tree,
an unrelated check, a failed result or a missing/empty log does not count.
After all results and logs arrive, an unchanged task still owned by that hold's
run moves to backlog with `review_evidence_received`. The event's typed
`held_review_evidence` decision records the outcome (`received`, or `findings`
on `review_evidence_findings`) and the held run it releases, beside the
unchanged note. Candidate resume reads that decision, and the note only on rows
written without one. A decision for another run, one that contradicts its
event, or a later status decision does not release the hold [ORB-43331].

Receipt queues fresh review, not acceptance: admission supplies verified
result/log pairs in the manifest's `satisfied_external_evidence`. The reviewer
records these checks as passed for the unchanged tree. Settlement re-reads the
artifacts against the final tree and resolves any repeated unavailable
requirement, including a renamed result path, before judging the verdict. An
otherwise complete evidence-only report settles as passing once all its
requirements are satisfied. Reviewer repairs that change the tree require new
evidence. The next delivery run resumes the held candidate rather than
implementing again (`resumed_held`). When that
resume or a completion rebase moves the candidate onto a new base, the
evidence still counts while `git patch-id --stable` of the whole base..head
change is unchanged, recorded as `evidence_carried` on the manifest and
certificate; a changed patch re-requests it with a typed reason. Every publication and validation
gate still applies. An operator block or later review decision
is never undone by a late artifact attachment.
Passing grants no lifecycle transition; `completion: review` still stops at
the handoff.

A claimed leaf's hold reaches the owner. Settlement pushes the held candidate
to `orbit-evidence/<branch>` on `origin`, apart from the delivery branch. The
leaf's settlement then releases the claim with the hold, so the owner keeps
the task in progress under `review_awaiting_evidence`; it does not block it.
A hold whose every requirement is `codeql` or a `linux` `host_sandbox_test`
is fulfilled by a Linux owner whose host can create Bubblewrap namespaces
(`review_evidence_fulfilment_pipeline`, one run at a time). The tick stands
down on another platform, a follower or worker, or a host without namespaces.
For a current hold, the run admits every command against its kind's allowlist, once the path and ownership guards pass (order below):

- `codeql`: only `scripts/codeql-rust-local.sh` with its own options and one
  query selector;
- `host_sandbox_test` [ORB-14334]: the same grammar as a claimed leaf's
  settlement below, an exact owner-required command or
  `cargo test -p <crate> --test <target> [<filter>]` or
  `cargo test -p <crate> --lib [<filter>]` using only
  `[A-Za-z0-9._/:@+=-]` and spaces. A single `--` may immediately precede
  the one filter; it normalizes to the same command as the plain filter.

A claimed before-landing review on a known non-Linux host records
reviewer-named Linux `host_sandbox_test` requirements as `owed_evidence`,
even without a matching workspace rule. Settlement adds any missing required
records as `not_run`, so a broader run's covered deferrals hold for the owner
and the received owed evidence can settle the held review. Failed required
checks and open findings still block.

The run first re-checks that the hold is current (`fulfil_evidence` compares
the run's `hold_key` against the task's current hold before `fulfil_hold`
runs): a stale queued key refuses as `hold_not_current` even with a disallowed
command and attaches nothing. For a current hold, path and ownership guards
precede admission, then one command outside its allowlist refuses the whole
hold with a typed reason (`command_not_allowed`, `shell_metacharacter`,
`argument_not_allowed`) before any host gate, so nothing runs and only the
refusal's log is attached. The run then gates on host (Linux platform and
Bubblewrap namespaces) and free disk, and runs each command at the fetched
held commit. CodeQL runs its script directly, without
a shell, in a standalone shallow checkout holding its own Git metadata,
confined by Bubblewrap. A sandbox test runs through `/bin/sh -c`, which
admission keeps to plain words, in a detached worktree with the validation
environment, outside any sandbox: the namespaces it tests cannot nest inside
another Bubblewrap sandbox. The detached worktree is removed afterwards. With
`workflow.validation_env.build_output_env` configured, the build output
goes to a host target keyed by the detached source path. The run leases it
while it runs, and the output stays after the worktree is gone until managed
worktree GC reclaims it ([compiler cache](../../runbooks/RB-05-compiler-cache.md#where-host-validation-builds),
[worktree reclaim](../../runbooks/RB-24-worktree-reclaim.md#host-validation-output)).
Without bindings the run injects no output path, so Cargo builds under the
detached worktree and the target goes with it. It is judged as a claimed leaf's run is (below). A complete CodeQL
run with an empty SARIF, or a sandbox test that executed and passed, attaches
the results above as `system`, with `os` for a test; anything else attaches
only the log, and the hold stays with a typed reason (`self_skipped`,
`no_tests_ran`, `test_failed`, `sandbox_unavailable`, …). Every attempt is
audited as `review.evidence_fulfilment` and commented on the task.

[ORB-18660] Results in a complete CodeQL run (`findings_reported`) are the one
refusal no later evidence on the same tree can clear, so they do not wait
under the hold. When every refusal of the run is that one, the run also
attaches `review-evidence-findings.json` as `system`: each result's check,
rule, message, file, line and first data flow, redacted and bounded, since
the SARIF is removed with the run's checkout. It then requeues the task to
`backlog` with `review_evidence_findings`, guarded like receipt (the hold is
still persisted and current). The next run's `candidate_resume` resumes the
held candidate for its implementer, `resumed_repaired` with trigger `review`,
whose output is the findings; a claimed leaf's implementer reads them in the
task's comments. This is not a reviewer's rework loop ([ORB-13891], retired by [ORB-13989]): a review's own
findings still settle as its verdict, and the repaired candidate gets a fresh
review that needs CodeQL on its new tree again.
The owner already runs its required validation on foreign heads under the
same host trust and with no sandbox, so the fulfilment is no new trust in the
candidate's own script or tests. Details are in the
[CodeQL runbook](../../runbooks/RB-04-codeql-local.md#owner-fulfilment) and the
[review gate runbook](../../runbooks/RB-16-review-gate.md).

A claimed leaf fulfils its own `host_sandbox_test` requirements before it
holds. An owner before-landing settlement also attempts this replay for an
otherwise evidence-only `incomplete`; its task is already in `review`, outside
the in-progress fulfilment tick's selection. The reviewer writes a question to
the owner on its own `escalation` line, starting with `Owner decision:`, and
attaching a report refuses the words elsewhere. An incomplete report that also
contains `Owner decision:` is not evidence-only: settlement does not run or
accept it, and it blocks, but it still records each admitted Linux
`host_sandbox_test` with a required unavailable record. A Linux owner fulfils
that hold while the task is blocked and the decision is open, and the task
returns to the backlog only once that decision is answered and the evidence is
recorded ([runbook](../../runbooks/RB-16-review-gate.md)). An explicit owner `reject` never
enters replay. Every agent lane runs inside Orbit's sandbox, where a nested one cannot
apply: macOS `sandbox_apply` fails with `EPERM`, and Bubblewrap cannot create
its namespaces. So the reviewer cannot run Orbit's sandbox tests, nor an
owner-required command that runs them. Settlement on the executing host is
Orbit's deterministic worker, outside the agent sandbox. When the report would
otherwise be an evidence-only hold, including a broader run whose every
deferred test a requirement covers (above), it runs each requirement whose
`os` is this host's and that no accepted result already satisfies. The command must be
either an exact owner-required validation command or
`cargo test -p <crate> --test <target> [<filter>]` or
`cargo test -p <crate> --lib [<filter>]`, with an optional single
`--` immediately before the one filter. A bare separator, extra arguments
and test-harness options are refused, and the command may use only
`[A-Za-z0-9._/:@+=-]` and spaces. A
command that fails these checks, or names another OS, is refused with a typed
reason (`shell_metacharacter`, `command_not_allowed`, `argument_not_allowed`,
`os_mismatch`) and never runs. An admitted command first has its candidate
checked against the held tree (`candidate_changed`). It then runs in a fresh
detached worktree of the final candidate with the validation environment,
and with `ORBIT_REQUIRE_SANDBOX_EXEC=1` on macOS. Its build output follows the
same contract as the owner fulfilment run above: a leased host target keyed by
the detached source path when bindings are configured, reclaimed by managed
GC, and no injected output path otherwise. It does not share the caller
checkout's target.

Its log is always attached. A run counts only if it exits successfully, prints
no sandbox-unavailable diagnostic, prints no skip notice (`SKIP:`, `DEFERRED:`,
`skipping`), and, for the `cargo test` form, passes at least one test. Failing
those checks leaves the evidence missing with `sandbox_unavailable`,
`self_skipped`, `no_tests_ran`, `tool_missing`, `timed_out` or `run_failed`, so
the claimed review holds as above. An owner landing review with missing
evidence keeps its published PR pending a recorded decision (§3.2). A failing
test (`test_failed`) fails the reviewer's
required record, and any broader record that deferred the test, and the
review blocks. A passing run attaches a result like
the operator's, with `os`, and settlement counts it on this tree, so the review
passes with no hold. The certificate's `host_evidence` lists every attempt.

An owner landing settlement writes its result and log as `system`. Claimed
results carry no writer class the owner accepts, so they count only in
the settlement that ran them. A passed claimed verdict's handoff pins each passing
result and its log under `host_evidence`. The owner reads both by digest and
accepts the handoff only if all of the following hold: each passing record is
pinned and no other ref is; the log is nonempty; the result is a passed
`host_sandbox_test` for the record's command and OS on the head tree; and the
certificate holds a passed required record for that command. A held
`linux` `host_sandbox_test` that the leaf's host could not fulfil, or that a
local review deferred, is fulfilled by a Linux owner as above; a `macos` one
waits for an operator's result.

A reviewer may forget to name owed evidence, or report a check as passed
when its host could not have run it. To close that gap, the workspace
declares what a claimed leaf owes, and Orbit derives the requirement instead of
reading it from the report. Each `[[review.host_evidence]]` rule
([config](../../config/11-review.md#owed-host-evidence)) names a `kind` (`codeql` or
`host_sandbox_test`), a display `name`, workspace-relative `paths` globs,
optional task `tags`, an `os`, the exact `command` and the result `artifact`.
The owner captures the rules in the review contract each claim carries. A rule
is owed when a claimed leaf's candidate changes a matching path, or its task
carries a listed tag [ORB-24940], and one of these holds:

- a `codeql` rule runs on a host of another OS, and the owner fulfils it on
  `os`;
- a `host_sandbox_test` rule runs on a host of that `os`, which runs it
  outside the agent sandbox at settlement, as above.

A local run owes nothing, because its host is the owner.

Admission lists owed requirements in the reviewer's manifest
(`owed_external_evidence`) and its own output (`owed_evidence`). The reviewer records each one as
a `required` `not_run` check, never attempts it, and copies it into
`external_evidence`. Settlement adds each owed requirement whatever the report
says:

- it replaces a reviewer requirement for the same check;
- it resets the check's required record to `not_run`;
- it excludes a reviewer record that ran the same CodeQL program with another
  command;
- it turns a passing verdict `incomplete`, with an `owed_evidence` escalation.

So a verdict whose only gaps are owed checks holds for them, while an open
finding or any other gap blocks as before. A reviewer that skipped or claimed
an owed check cannot ship the candidate unverified. The certificate records
the requirements in `owed_evidence`.

[ORB-15630] A before-landing review on a claim host of a known OS other than
Linux does not hold for Linux CodeQL that the pull request's hosted CI runs.
[ORB-15677] Only a rule that names that hosted check (`hosted_check`) makes
its requirement owner-owed: its candidate is already published, the named
check runs the rule's command on it, and the owner's landing waits for that
check to pass. Admission and settlement split such a requirement out as
owner-owed (`owner_owed_evidence` in the manifest, the admission output and
the certificate). The reviewer neither attempts nor names it. Settlement
removes Linux CodeQL the reviewer named for the same command and excludes a
record of the check that did not fail, with a note naming the owner and the
hosted check. A failed record still blocks, and a record of a check still
pending is never excluded. A rule without `hosted_check` and Linux CodeQL the
reviewer names that no such rule covers hold the review as above, so a custom
query or a workspace without hosted CodeQL never loses its obligation.

The owner enforces owner-owed evidence. Handoff acceptance refuses a
certificate whose `owner_owed_evidence` names a check its captured rules did
not declare hosted for a before-landing review. `handoff_land` merges only once
each owed hosted check reports an explicit success (CheckRun `SUCCESS` or
StatusContext `SUCCESS`) in the pull request's status rollup for the pinned
head. It waits while one is absent, running, or completed `SKIPPED` or
`NEUTRAL`, and stops when one failed, independent of branch protection.

The same review decides the owner's required gates from the claim host's own
runs. `claim_validate` ran them natively, outside the agent sandbox, on the
published head. Admission reads that step's results for the admitted head
(`host_validation`), and settlement replaces the reviewer's sandboxed record of
each gate with the host's outcome:

- a host pass counts as the required pass;
- a verified known red counts as known red;
- any other failure rejects (`host_gate_failed`).

A review whose only blockers were those gates and owner-owed CodeQL, with no
open finding and no pending evidence, settles `accept`. The certificate
records the results in `host_validation`
([runbook](../../runbooks/RB-16-review-gate.md#sandboxed-reviewers-on-a-claimed-leaf)).

When owed evidence arrives, a fresh reviewer is not needed. Receipt moves the
task to backlog with `review_evidence_received`. The owner's own next run then
resumes the published held candidate without the implementer (`resumed_held`).
Its admission decides `evidence_received` when all of these hold:

- the hold names only checks its certificate recorded as owed;
- every one of them has arrived;
- the certificate made no repair commit;
- the rebuilt candidate has the held tree on the held base, under the same
  task meaning.

On that decision the review step is skipped. Settlement takes the findings,
records and verdict from the held certificate, which `resumed_hold_attempt`
names, and the arrived evidence passes it. Every publication and validation
gate still applies. A different tree or base, a reviewer repair, or other
evidence sends the candidate to a fresh review as above.

## 5. Budgets

The ledger is keyed by workspace, sorted task set, base branch, and delivery
run lineage: the first run of the resume chain (`retry_source_run_id`). A
resumed run shares its source's ledger, so resuming never resets the budget;
a fresh delivery run of the same tasks — the re-admission after a block —
starts a new lineage with a full budget [ORB-13890]. Settlement uses the
lineage its admission named. The first budget written on a lineage is
captured; a later config change cannot expand or replace it. Each candidate
(head commit plus task meaning) gets one review [ORB-13992], reserved before a
reviewer launches: once an attempt on it settles with a final verdict, or its
reviewer runtime reaches `review.minutes`, the candidate is not reviewed again.
A changed candidate — new implementation work or a completion rebase — is a
new review with its own minutes. The PR pipeline checks the same lineage
before `implement_bundle`: a resumed lineage whose latest candidate spent its
minutes without a verdict refuses without invoking the implementer. A
candidate that was reviewed does not block the preflight, since new work makes
a new candidate. This preflight reserves nothing and writes no reviewer
manifest; final admission still atomically checks the candidate.

An operator can renew a selected lineage with
`orbit task review-reset <task-id> --lineage '<exact-lineage-key>' --reason '<decision>'`.
The refusal names this command. The equivalent MCP action is
`orbit.task.recover` action `review_reset` (served with `orbit mcp serve --operator`), with
`workspace`, `id`, `lineage_key`, and `reason`. Interactive CLI callers have operator authority; noninteractive operators
use the audited `ORBIT_OPERATOR=1` override. Ordinary agents and managed
runs cannot reset budgets. The lineage must contain the selected task.
The decision atomically closes an open attempt, records actor, time, reason,
previous budget and consumption, and starts a fresh allowance. All attempts
and earlier decisions remain; the next attempt uses index N+1. Late
settlement or reviewer events for retired attempts are refused. A reset does
not approve a verdict or a merge. Inspect the returned ledger after a lost
reply before repeating a reset.

By default the captured limits remain. Pass `--adopt-configured-budget`
(MCP `adopt_configured_budget: true`) to explicitly adopt the currently
configured limits. Raising config alone never changes a ledger.
For ledgers poisoned by old timeout wall-clock accounting, copy the exact
lineage key from the original refusal or review manifest, record why the
charge is invalid using the reset command above, and resume the delivery.
This also supports the older task/base keys that predate run-root lineages;
no hand-edit of SQLite or task state is needed.

The lineage is charged reviewer process runtime, not wall time. The engine
reports the start and end of every reviewer dispatch — each retry and the
post-recovery re-attempt included — and the attempt accumulates what they
add up to. The charge recorded at release is a floor, not a freeze: reviewer
runtime recorded afterwards still counts against `review.minutes` before the
attempt is settled, and a later start is bounded by what those invocations
have already spent. Retry backoff, `step_failure_recovery`, the gate's own
steps, and time between a run's end and its resume are never charged. A
reviewer whose end was never reported (its process died with the run) is
charged up to the run's end, never past its start plus its own wall-clock
bound.

No attempt stays open after its reviewer step fails or its run ends. The
failure handoff releases every attempt the run admitted that has no verdict —
for a bundle as for a single task, before any task-shaped check — settling it
`incomplete`, marked released, with the reviewer runtime charged so far. Run
finalization releases whatever a terminating run still holds, whether it
failed, was cancelled, or was found dead and interrupted, so a fresh lineage
never strands the old one open; the ledger indexes the run holding each
lineage (store migration `lineage_holder_run`) to find them. The next
admission of a lineage also releases an attempt another run left open. A
resumed run that reuses the admission checkpoint may still settle a released
attempt with its verdict, keeping the runtime already charged and adding the
reviewer runtime it records; a released attempt that a later start superseded
is stale.

A reviewer whose envelope declares failure (`status: "failed"`, exit 0)
because a required check could not run on its host still leaves its report
[ORB-25667]. Before the step's failure stands, the engine asks the host
whether that report is a readable report for the open attempt on the admitted
candidate (uncommitted reviewer repairs included), of a single task, with an
`incomplete` verdict, no open finding, and records that establish the
candidate once every external check it names passes. Only then does the
reviewer step succeed, with `reviewer_declared_failure` in its output, so the
gate's own settlement authenticates the report, commits the repairs and
decides the evidence hold as for any report. A timeout, a reserved or typed
failure code, a missing or mismatched report, a reject, an open finding or
any gap beyond the named checks keeps the step failed and releases the
attempt as above.

`review.minutes` is a wall-clock limit on the candidate's review. Each
reviewer invocation records its start, and the ledger sets its deadline to
the seconds the candidate has left; the engine sets the reviewer's wall clock
to that deadline, longer or shorter than the activity's own; the manifest's
`remaining.seconds` advertises that same deadline. A reviewer that runs to its
deadline spends the review's minutes; a continuation exists only for an
invocation that ended earlier with time left. The engine refuses the
step (`review_minutes_exhausted`) when nothing is left. An accept that
finished within its deadline settles on its evidence. A reviewer commit costs
no separate budget; there are no reviewer-start counts or repair cycles.
Exhaustion holds the run at admission (`review_budget_exhausted:
review_candidate_reviewed | review_minutes_exhausted`) [ORB-25395], including the early
minutes preflight. This typed delivery hold runs no retry, recovery or failure
handoff and is excluded from run failures. It preserves the task status,
ledger and operator recovery text, reserving no new review. After a recorded
local `review-reset`, the held run can resume in the same lineage; a claimed
leaf instead needs the owner to requeue the task for a fresh claim. Provider token/cost
caps are not enforced; usage stays unknown.

## 6. Managed completion and landing

`pr_complete` under a gate pins the provider-reported PR head against the
reviewed head before merging (`review_gate_stale` on a moved head), then sends
that SHA as the `sha` precondition on GitHub's synchronous REST merge mutation.
A push between inspection and mutation is rejected by the provider. Gated runs
wait locally for pending checks; they never enable auto-merge or enter a merge
queue. Queue-only branches and other unsupported synchronous merges fail closed,
leaving the task in review. The one refusal retried is GitHub's "Base branch was
modified" (HTTP 405), raised when another merge lands first [ORB-14205]: after
the ordinary poll wait, completion re-reads the PR, reapplies its head, branch,
base, check, review and merge-policy gates, and resends the same `sha`, for at
most three requests within the unchanged wait budget. `handoff_land` applies the
same retry and ceiling to its synchronous merge, resolving each refused intent as
unmerged before it asks again [ORB-21765]. Merge-authorized runs
without a pinned head wait the same way and send the same synchronous
guarded merge once mergeable; neither pinned nor unpinned completion
enables auto-merge or queues a deferred merge. See the
[provider merge contract](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request).

If the host's GitHub quota guard refuses a completion merge
before dispatch, completion records proof against that attempt's write-ahead
record and holds as `delivery_merge_quota_unsent`. Earlier attempts retain
their mutation provenance. A resumed completion waits for the recorded reset
and available quota, then re-observes the pull request and its gates on the
same reviewed head before asking GitHub to merge.

The exact `gh: Merge already in progress (HTTP 405)` diagnostic, with an
empty or consistent JSON error body, instead permits up to three read-only PR
observations. Completion uses its ordinary poll waits and original deadline,
with a separate counter from base-modification retries, and requires the same
strict merged evidence described below. It never resends the merge or enters
repair while that merge is in flight. Reaching the observation ceiling leaves
the task in review. `handoff_land` takes the same three read-only observations,
its ordinary poll waits and its original deadline, on a counter independent of
base-modification retries. It completes only when a read reports the pinned
head merged under landing's existing delivery evidence (merged state, pinned
identity and a merge commit). It never resends the merge. Reaching the
observation ceiling holds the run as `delivery_merge_in_progress` rather than
failing it. A deadline that arrives first keeps the existing landing timeout.
Other HTTP 405 refusals still fail on the first request.

The exact `gh: Pull Request has merge conflicts (HTTP 405)` diagnostic, with an
empty or consistent JSON error body, means the base advanced into a conflict
after completion read the PR as mergeable [ORB-27415]. `pr_complete` makes
one status read within the original deadline. Only the same open PR, head
branch, base branch and refused head, now reporting `DIRTY`, enters the
ordinary conflict path, with its ownership, `review_gate_stale`, auto-fix
admission and rebase rules; under auto-fix a read that also shows failed checks
does not, since the polled conflict path settles those first. A changed head, a
closed, merged or non-conflicting PR, or a failed read keeps the original
merge failure. This path never sends another merge. `handoff_land` does not opt
in, so the refusal still fails its landing.

A narrowly classified synchronous server failure (HTTP 500, 502, 503 or 504),
or a response that ends before it decodes (`unexpected end of JSON input`, with
an empty or truncated body) [ORB-28591], can mean that the merge landed but its response
was lost. `pr_complete` makes
one fresh authenticated status read within the original completion deadline.
It accepts only explicit `MERGED` state with a merge timestamp and commit for
the same published/reviewed head, PR number, repository URL, head branch and
base branch, through the existing delivery and review landing checks. It never
sends another mutation on this path. An open or closed-unmerged PR, changed
identity, missing or contradictory evidence, or an unavailable read retains
the original merge diagnostic, mutation provenance and task review state.
A failed response does not establish managed-merge attribution. Exact
server diagnostics and consistent error bodies are required; policy, queue,
protection, auth, timeout, mixed diagnostics and invalid successful responses
retain their existing failures. A merge sent without a head condition
does not opt in.

After a before-landing review (§3.2) `complete_pr` also receives
`landing_reviewed_head_sha`. When set, that head is the reviewed head the PR
must report and the `sha` the merge sends; when a reviewer fix moved the PR
there, it is the published head and the head it replaced the previous one.
A head pushed after the review settled is therefore refused before any merge.

A conflicting reviewed PR is never merged as rebased, unreviewed content
[ORB-13890]. `complete_pr` runs with `re_review_on_conflict`: it rebases the
branch locally through the pinned `git_rebase` (a real conflict still reaches
`pr_conflict_recovery`), publishes nothing, completes no task, and returns
`re_review_required` with the rebase checkpoint. The pipeline then reviews the
rebased head as a new review in the same lineage (`re_review_gate_admit`,
`re_review`, `re_review_gate_settle`, and `re_review_validate`, which runs the
post-sync build check on a rewritten head and the required list on a reviewer
commit), republishes the reviewed final candidate under a
lease on the old published head (`re_push`), and completes it
(`complete_reviewed_pr`). The base can move again under that re-review
[ORB-14332], so `complete_reviewed_pr` also runs with `re_review_on_conflict`
and `pr_conflict_recovery`, and one more round of the same steps
(`re_review_gate_admit_2` with `re_review_after: complete_reviewed_pr`,
`re_review_2`, `re_review_gate_settle_2`, `re_review_validate_2`, `re_push_2`,
`complete_reviewed_pr_2`) reviews, republishes and completes the head it
rebased. A conflict at `complete_reviewed_pr_2`, a caller without the flag, a
non-accept re-review, or a failed revalidation keeps the published PR and the
task in review. When the base advances again between a step's conflict
recovery and its retry, the retry carries the certified recovered head onto
the new base, or recovers a conflicting advance once more, before handing the
head to re-review; a step follows its base at most twice per run
[ORB-14393]. Exhaustion raises the typed `base_chase_exhausted` delivery
hold, keeping the last certified recovery, published PR and task in review
[ORB-21441]. The owner drain's next adoption pass resumes that held leaf
through its checkpoints under the same completion and auto-fix grants,
without spending an out-of-run repair admission. Each resumed run has its
own bounded chase budget; the inherited recovery still requires the source
host's certificate and same-job retry ancestry. A resumed run may yield
again for this reason. Other held deliveries and repeatedly interrupted
workers retain their existing recovery rules. Adoption still requires an
open PR on the recorded branch, tasks in review, no live owner or existing
retry, and available host capacity; claimed executions are excluded.
`complete_pr` is skipped on review-only and no-diff routes, and a `when:` may
not read a skippable step's output, so `re_review_gate_admit` and
`re_review_gate_settle` always run: with `re_review_after: complete_pr` the
admission reads that step's checkpoint from the run's recorded pipeline (a
resume inherits it), answers `re_review_not_required` unless it asked for a
re-review, pins the recorded rebase base, and fails when the worktree head is
not the recorded rebased head. Its `applies` gates the remaining steps of
its round; the second round reads `complete_reviewed_pr` the same way.

After the verified merge, completion reads the merge commit,
fetches it, and records a landing: `fast_forward`, `squash`, `merge_commit`,
or `rebase` when the landing started from the reviewed base tree and produced
the reviewed final tree, otherwise uncovered with `base_changed`,
`candidate_changed`, `objects_missing`, or `mapping_unknown`. An externally
completed merge (including one observed while polling) is recorded as uncovered
with `external_landing_race`; the landing audit includes `managed_merge`, which
requires a conditional mutation response matching the subsequently observed
merge commit. A landing is never fabricated.

### 6.1 Completion holds [ORB-23322]

The before-landing review limited to certain paths (removed in [ORB-22808] for
disuse) was a *review* gate. Completion holds are a *completion* gate: they
decide whether a run granted `--complete` may finish without a person, scaled
by the risk of the change rather than by who wrote it. Some paths always need a
person (CI workflows, release and installer files, store migrations, sandbox
and credential code) and so do the hardest tasks. Start strict and loosen with
evidence.

**Authority.** `CompletionPolicy` (`crates/orbit-types/src/workflow/ship.rs`)
stays the only grant of `done`, per invocation and never derived from
configuration. `completion.hold` can only lower it: the rules are read only
when a completion was actually granted — the run's input carries
`completion: done`, or the owner's standing policy
(`workflow.distributed_completion = "done"`) authorized the landing — and a
matching rule replaces the `done` outcome with the one a run without
`--complete` reaches. A watch-only auto-fix run has no completion to hold,
and under the `review` policy neither does a claimed handoff: every landing
there was already approved by a person.

**Rules.** `[[completion.hold]]` is an ordered `array<table>` registered in the
config key registry (Review section). Each rule sets at least one of `paths`,
`complexity_at_least`, `types` and `tags`, plus an optional `name`; it matches
when any of its fields matches, and the first matching rule, in order, is
recorded. `types` are the task's `type` (`feature`, `bug`, `refactor`,
`chore`), not the `workflow.task_types` classification. Admission
(`crates/orbit-config/src/completion_hold.rs`) fails load on an unknown key
(`deny_unknown_fields`), an unknown type or complexity (`unassessed` included),
a glob `PathFilter` refuses, a blank name, glob or tag, an exclude-only `paths`
list and an empty rule, so a typo cannot silently let a risky change land.
Admitted rules reach the engine through the `completion_hold_rules`
`RuntimeHost` accessor.

**Where it is decided.** `pr_complete` evaluates the rules after it resolves
the bundle and PR and *before* it drives the merge, against the files the pull
request changes: `git diff --name-only <base>...<published head>` in the run's
worktree, where `<base>` is `origin/<base>` (the local branch under
`base_sync = local`) — the merge-base diff the forge shows. The task's declared
`context_files` are never used. An unreadable diff holds under any rule with
`paths`. Conflict recovery (`pr_conflict_recovery`, then `complete_pr` again on
the rebased head), the re-review rounds (`complete_reviewed_pr`,
`complete_reviewed_pr_2`) and a final-recovery `resume` all re-enter
`pr_complete`, so the rules are evaluated again on the head they would merge.
A no-diff completion and a final-recovery `complete_no_diff` carry no diff of
their own; only `complexity_at_least`, `types` and `tags` apply there, the
latter lowering the decision's completion to `review` before the host applies
it. Local delivery (`task_local_pipeline`, [ORB-23365]) decides the rules in
its `git_merge` step — the fast-forward is that route's merge, and
`task_complete` runs only after it — against the same merge-base diff of the
worktree candidate, so a held candidate never reaches the base, the push or
completion. An owner's landing of a claimed leaf under
`workflow.distributed_completion = "done"` ([ORB-23365],
`vcs/delivery/landing/record.rs::completion_hold_stop`) decides them against the
accepted candidate: a pull request on its first still-unmerged observation,
with the candidate's objects fetched from its source branch so
`pull_request_changed_paths` can read the diff; a local candidate against
the pinned base-to-candidate diff, after the already-contained fast path; a
no-diff or already-landed candidate on the task alone. A candidate a person
already merged or landed is settled as that fact and never held after it.
The canonical `complete_tasks` transition refuses planned tasks matching a
task-field rule as the last guard behind every route.

**Outcome.** A held pull request is left open and ready, and its tasks in
`review`, exactly as a run without `--complete` leaves them; with auto-fix the
step still watches and repairs the PR with merge authority withdrawn. A held
local candidate stays on its branch unmerged, its run ending in `review`
with the merge step reporting `merged: false`. A held owner landing records
a non-repairable stop before any merge intent, so the attempt settles
unmerged and unlanded and an operator retry re-decides the rules. Every
task of the bundle gets a comment and a `completion_held` history entry whose
typed decision (`TaskDecision::CompletionHeld`) names the rule, the field, the
configured pattern, what it matched, the run, and the bundled task when
another task matched. A repeat of the same hold by the same run is not
recorded twice. The `complete_pr` step succeeds with `held_task_ids` and
`completion_hold` in its output; nothing is reported as failed. The task show
record projects the hold as `completion_hold` while the task is still in the
review it was held in; `orbit task show` prints it as `Completion Hold:`. The
dashboard normally shows it under **Held for review** in Overview and records
it in task history. For an owner-landing hold on a claimed leaf, the Overview
row is hidden only while the current stopped landing is the run named by the
hold and Delivery shows that same hold as held for a person. If approval is
withdrawn, Delivery shows the withdrawal and Overview keeps the task's current
completion hold under **Held for review**, even when the stopped landing and
hold name the same run. The independent task-history entry remains visible in
either case.

**Worked example.** The [configuration reference](../../config/11-review.md#completionhold--keep-risky-completions-in-review)
gives an example set of rules for a repository like Orbit's: CI workflows,
release and installer files, store migrations, sandbox and credential code,
and `xhard` tasks. It is an example to adapt, not a setting Orbit applies. The
built-in default is no rules, and whether a workspace sets any is the
operator's decision; `orbit config show` reports the rules a workspace has set.

**Out of scope.** Approval tiers, a model-based risk classifier, and automatic
tightening on revert rate (a possible follow-up once escaped-regression data is
per window).

**Built in part.** [Base CI evidence](./specs/base-ci-evidence.md) defines how a
partial criterion owed to `base_ci` names its proof and how settlement checks it
[ORB-39797]. A handoff now names the proof; no step observes it yet.

## 7. Delivery coverage

Delivery observation asks the host store for passed certificates whose final
tree equals the landed tree, verifies the certificate objects still exist and
every task still has the reviewed meaning, and lets
`orbit_automation::review::exclusion` decide: same base tree, same final
tree, no contradicting managed landing. The exclusion carries the
certificate's assurance.

A landing whose base moved after review is covered by a second rule
[ORB-15193], used only when the provider reports the landed pull request's
head as the certificate's final candidate commit (`handoff_land` pins that
head in the merge call, so the provider merged exactly what was reviewed).
Observation records the head with the pull request's association and also
looks up certificates by that head's tree. The reviewed base must be an
ancestor of the landing's actual base, and a conflict-free
`git merge-tree --write-tree --merge-base=<certificate base> <landing base>
<final candidate>` must produce the landed tree exactly. Such a landing is
excluded with the distinct assurance `rebased_clean`, readable in the
consumer's `excluded` list beside the certificate's attempt. A base change
the reviewed patch conflicts with (and any hand resolution of it), a head
pushed after review, a rewritten base, or any other edit stays an ordinary
obligation. An association recorded before the head was kept, or a landing
with no pull request, gets the exact-tree rule only. A managed landing
record that `complete_pr` wrote as uncovered still refuses the exclusion.

Only a `landed_code_review_v1`
consumer excludes; QA counts every landing. Excluded landings leave
`pending`, live in the consumer's `excluded` list, do not count toward the
threshold, and are absent from `examined_deliveries`. An exclusively excluded
prefix advances the covered cursor without an examination receipt so
observation cannot stall; interleaved exclusions travel with the next frozen
batch as readable context (`exclusions`) and retire with that examined
range. Later edits, task drift, a different base, an unreviewed conflict
repair, missing objects, or an external landing race keep the landing an
ordinary obligation. Exclusions apply when a landing is first
observed; a certificate that arrives later does not rewrite pending debt.

## 8. Surfaces

`orbit config show`, `orbit doctor`, the dashboard Config tab and
`orbit.drain.probe` report every review switch with its source (§1); doctor
prints a before-landing line beside the before-PR one. `orbit task show --json`, the task API, and the
task detail view carry a `review` block: verdict, assurance, reviewer
(including `same_model_as_implementer`), base/reviewed/final candidate,
implementation and reviewer commits, findings, validation, consumed and
remaining budget, landings, and stale-gate reasons. Auto-task inspection and
the automation panel show `excluded` landings with their certificate. Audit
rows `review.gate` cover preflight, admit, settle, release, and landing. A
completed settlement or landing check records `success`, even when its verdict
blocks delivery or its landing is uncovered; read `outcome.verdict` and
`outcome.escalation` for settlement, and `covered` and `reason` for landing.
Admission capability refusals, including exhausted budgets, record `denied`
with an error message. Gate execution errors record `failure` with an error
message. Audit status measures the call, not review acceptance or coverage;
certificates and landing records remain the authority for those outcomes.
Reset decisions are retained atomically in the lineage ledger alongside the normal
`orbit.task.recover` action `review_reset` dispatch audit. Task artifacts
`review-manifest.json`, `review-report.json`, and `review-gate.json` are the
durable evidence.

### 8.1 Screenshot evidence in the pull request body [ORB-18351]

A UI change's reviewer on the forge sees attached screenshots in the body
that `pr_open` writes. A `ui`-tagged task's body carries an optional
`## Screenshots` section built from the
task's `screenshots/<view>-<theme>-<width>[-before|-after].<ext>` artifacts
([configuration reference](../../config/12-delivery.md#delivery-templates-pr-commit-and-branch)).
When no screenshots are publishable, the section contains
`No screenshots attached.` and is never a missing required section; the
configured missing section policy does not draft or refuse the PR for it.
Task-artifact evidence for actual UI changes remains governed by the workspace
guide.
Task artifacts are not reachable from the forge, so before rendering,
`pr_open` writes exactly those images as one tree and publishes it through
the private `push.evidence_ref` operation to the task's permanent ref
`refs/orbit/evidence/<task-id>`, outside `refs/heads`. The operation reuses
the tip when its tree is unchanged (a retried or resumed `pr_open`) and
otherwise chains one commit onto the tip without force, so every commit an
earlier body linked stays reachable. Image links pin the commit sha, never
the ref name. No step deletes the ref: candidate-ref, automation-pin and
rescue-ref cleanup do not reach `refs/orbit/evidence/`.

**Forge check (2026-10-25).** The design depended on GitHub serving
`blob/<sha>/<path>?raw=true` for a commit reachable only from a ref outside
`refs/heads`, with an append-only, never-merged `orbit-evidence` branch as
the fallback. GitHub serves it, so the fallback is not used. Evidence:
commit `7900ae80aaf5561550332097c2b0ca5b9df8b271` of
constellation-works/orbit, which Orbit pushed to
`refs/orbit/candidates/ORB-18099/jrun-20261025-1451-c1` and which no other
advertised ref (heads, tags or `refs/pull/*`, 6,423 in all) names.
`https://github.com/constellation-works/orbit/blob/7900ae80aaf5561550332097c2b0ca5b9df8b271/docs/CONFIG.md?raw=true`
answered `302` to `/raw/<sha>/docs/CONFIG.md`, then `200` from
`raw.githubusercontent.com`, with bytes whose SHA-256 equals that commit's
blob and differs from its parent's. The check was read-only: the sandbox
that ran it held no push credentials, so it used a ref Orbit's own delivery
had pushed rather than a new probe. An evidence ref is the same kind of
non-branch ref on the same repository.

## 9. Compatibility and rollback

Existing runs without a `review` snapshot behave exactly as before. The
seeded cron `code-review` auto-task and any custom definition stay untouched;
migrating to delivery-triggered review remains the explicit edit described in
[delivery automation operations](../automation-triggers/references/operations.md).
To roll back, set `review.timing = "off"` (and toggle the
`delivery-code-review` consumer on for after-landing review, §1): future
submissions capture the new value, admitted runs keep their gate, and
certificates, ledgers, and landings stay readable. An older binary cannot settle an
in-flight gate; drain gated runs with a supporting binary before downgrading.
External evidence attached before writer classes has none, so an in-flight
hold waits for an accepted writer to attach it again; owner fulfilment does
so for a `codeql` or `linux` `host_sandbox_test` hold on its next tick.

## 10. Concerns & Honest Limitations

- Coverage is exact-tree, plus the `rebased_clean` rule (§7) for a reviewed
  head merged cleanly onto a base that moved. A clean textual merge is not a
  semantic review of the combination: a base change that interacts with the
  reviewed patch without touching the same lines is covered unreviewed.
  Any other landing that is semantically identical but not byte-identical
  to the reviewed candidate, or to its clean merge onto the moved base,
  stays an ordinary review obligation. Content-equivalence coverage is not
  implemented.
- Reviewer fixes are validated, not independently reviewed. An
  `accept_with_fixes` verdict carries the weaker assurance
  `independent_review_with_self_authored_repairs` and says so; owner
  revalidation checks the fixed head's ownership and required commands, not
  its intent.
- Provider token and cost caps are not enforced; only reviewer runtime is
  bounded, so reviewer spend stays unknown.
- `review.timing` `before_pr` and `before_landing` have no meaning on the
  local-only delivery route and are refused at submission rather than
  downgraded.
- A before-landing reviewer's fixes reach the open PR as a commit, not as a
  "Review fixes" section in its body: the body was written at `pr_open`. The
  findings comment on the task carries them.
- An owner before-landing evidence-only gap is not held for its evidence: the
  PR is already published, so it leaves the PR open in review like any other
  `incomplete`. A claimed leaf instead releases its claim with the evidence
  hold while its owner's task is still in progress. An incomplete review whose
  escalation contains `Owner decision:` still records its admitted Linux
  `host_sandbox_test` requirements and blocks; the owner fulfils them while
  that decision is open.
- The resolved-policy version is 5 with before-landing review, and the
  distributed pull request schema changed with the ship contract's
  `before_landing`: owner and followers must run matching builds.
- A denied required check is not evidence either way: it keeps its own
  `validation_unavailable` reason instead of counting as a failure.
- A failed `review_validate` leaves a certificate that says
  `accept_with_fixes` beside a blocked task. The handoff comment is one line
  pointing to `orbit run show <run-id> --json`; the typed detail is recorded
  as a `RecordedReviewFixValidationFailure` history entry, and nothing
  rewrites the recorded certificate.
- The `operator` writer class rests on the same process identity as other
  operator decisions: an agent envelope or managed-run marker in the
  environment excludes it, but the environment is not authentication. A
  process that removed both and could still write the task store directly
  would be classed as an operator.
- An owner-fulfilled `host_sandbox_test` runs the candidate's tests with no
  sandbox around them, because Orbit's sandbox tests cannot run inside one.
  The allowlist bounds the command, not what the candidate's test code does;
  the trust is the same as required validation's.
- Final recovery may `resume` a rejected run from a step of the failed
  phase. That is an operator-grade decision by the recovery crew, not a
  second review round the pipeline schedules.

### Selective contract compatibility and model capture

> **Removed [ORB-22808].** History only: no binary captures a selective
> policy or model any more, and a captured one is ignored. Layout migration 4
> stays as frozen history.

Selective delivery authority is protected by breaking workspace layout migration
4, `selective-review-contracts`. It rewrites no task, run or certificate. New
binaries continue to honor legacy admissions with no selective policy; older
clients must refuse the newer workspace generation instead of discarding the
new contract fields. Use the guarded updater and upgrade long-lived clients
before admitting selective work; do not bypass a live-client generation hold.

Owner-local admissions freeze the existing diff-lines model (including an
explicit unavailable/no-fit identity) in the immutable policy digest. A later
candidate or receipt cannot replace or refit it. Claimed execution currently
freezes `owner-risk-model/unknown`: probes do not durably authenticate a fitted
snapshot, so follower-local coefficients are never accepted. The captured
`unknown_risk` rule decides this case (default: review). Calibrated follower
risk estimates remain unavailable until a durable owner snapshot seam exists;
path predicates continue to use the complete owner-verifiable diff.

A fitted identity embeds its fit window and the history it was fitted on, so
it can differ across captures as time or history changes. An
unavailable/no-fit identity carries no timestamps and may repeat for the
same configuration, and fitted captures in the same second with unchanged
evidence can also match. Upgrade resume
and completion observation therefore judge a captured selective policy changed
only when an operator predicate (`mode`, `risk_threshold`, `paths`,
`unknown_risk`) differs from today's. The frozen identity, the digest derived
from it and the provenance map are ignored in that comparison; the run keeps
its captured policy, and the gate still applies it.

Selection receipts retain their original candidate identity across trusted
reviewer repairs. Only a passed host settlement can advance the completion pin
to the certificate's final candidate; claimed acceptance verifies that the
certificate's reviewed candidate is the original selection and its final
candidate is the handed-off head. External pushes and rebases remain stale.

## Task References

- [ORB-20099] — shipped staged before-PR deprecation (§1.1), preserving legacy input semantics, admitted runs and review evidence; prerequisite to [ORB-20087].
- [ORB-20087] — shipped configurable risk/path before-landing selection (§3.3), default off, including observation, exact-head receipts and owner/follower compatibility; symbol triggers deferred.
- [ORB-11333] — implements independent review policy, the before-PR gate, lineage budgets, and delivery coverage.
- [ORB-11528] — adds validation-record roles to the certificate contract.
- [ORB-11545] — tightens what a superseded validation record may claim.
- [ORB-12491] — retires epic assembly, the one caller that gated a combined candidate later.
- [ORB-13890] — closes failed attempts, keys budgets per delivery run lineage, adds gate retry/recovery, tolerant report reading, and the completion re-review.
- [ORB-13891] — added an implementer rework loop for `changes_required`; retired by [ORB-13989].
- [ORB-13896] — carries after-landing review as the `delivery-code-review` auto-task, switched with `orbit auto-task enable|disable`.
- [ORB-13989] — the reviewer fixes its findings as a second commit, comments them, and owner validation reruns on that head; retires the rework loop and repair-cycle budget.
- [ORB-13992] — splits review into the `review.before_pr` switch and the `delivery-code-review` auto-task flag, makes `review.minutes` the wall-clock limit of one review per candidate, and retires `operation.review_policy` and the reviewer-start budget.
- [ORB-13990] — the reviewer may change any path the repair requires; settlement and revalidation widen selectors with review provenance instead of downgrading or failing.
- [ORB-14205] — retries the synchronous merge when GitHub reports the base branch was modified, after re-checking the pinned head.
- [ORB-14312] — matches a superseded check to its replacement by effective identity in either report order.
- [ORB-14322] — a required pass replaces a superseded attempt of the same effective identity regardless of record order.
- [ORB-14332] — a base move during re-review gets another review round instead of leaving a recovered conflict blocked.
- [ORB-14370] — gives required validation records a stable `id` and `retired_validation`, compares retained obligations by id, and refuses a dropping revision at attach.
- [ORB-14393, ORB-21441] — a completion step follows a moving base at most twice per run, then holds as `base_chase_exhausted` for the owner drain to resume.
- [ORB-14192] — adds the `diagnostic` role, binds controls and diagnostics to scope-checked sources, and retains report revisions so a replacement cannot drop a required check.
- [ORB-14434] — a reviewer's host-verified claim that a failed required check fails the same way on the pinned base holds the task for the red base instead of blocking it.
- [ORB-14334] — a Linux owner fulfils held `host_sandbox_test` evidence that nested agent sandboxes cannot produce, and a pass that deferred its sandbox-confined path no longer counts as executing it.
- [ORB-14616] — a counterfactual names mutation targets apart from its sources, and one shape defect returns to the reviewer once.
- [ORB-25667] — a reviewer that declared failure over a host-denied check reaches settlement when its report is evidence-only, instead of failing the run.
- [ORB-14632] — settlement compares each mutation target with rename detection off, so a modified, deleted or moved target fails.
- [ORB-14684] — a failed check the owner trusts (`workflow.required_validation_commands` or `review.baseline_commands`) can no longer be filed as a `diagnostic`; the baseline list is captured with the admission and recorded on the certificate.
- [ORB-14849] — adds `review.before_landing`: the reviewer reviews the open PR while hosted CI runs, completion merges only the head it settled, any other outcome keeps the PR open in review, and a claimed leaf reviews its PR before handing it off.
- [ORB-15083] — treats a `not_run` diagnostic as a skipped check under the wrong role, and names whether a trusted command is required, excluded or owner-owed.
- [ORB-15122] — when the host refutes a red-base claim, the host's run on the final candidate decides that check.
- [ORB-15131] — a base run that executes no counted test, or tests another selection, is not comparable and settles `incomplete`.
- [ORB-15193] — covers a landing whose base moved after review when that landing is a clean rebase of the reviewed head.
- [ORB-15287] — lets the implementer hand off an affected-test gate whose only gap is nested-sandbox deferral notices.
- [ORB-15328] — settlement attributes a failed check to the base by replaying only its failing tests there, or reading a full result cached for that base, and reserves a quarter of the review budget for that replay, naming a candidate rerun cut at the reserve.
- [ORB-15350] — a base replay stopped at its deadline is inconclusive and is not cached, preventing a shortened review deadline from poisoning the baseline result cache.
- [ORB-15375] — a candidate whose failing tests are a subset of the red base's proceeds and records `known_red` instead of holding.
- [ORB-15409] — defers macOS Seatbelt `sandbox-exec cannot apply a profile` skips to a host replay.
- [ORB-15516] — the implement step derives `deferred_sandbox_validation` from the gate summary instead of a hand-written record.
- [ORB-15546] — settlement applies required validation's known-red rule to a confirmed red-base claim: a candidate failing only tests the base fails too settles accept, its record still failed, with the certificate's `known_red` as the evidence coverage reads.
- [ORB-15587] — defers a macOS claimed leaf's `ps denied` skips to a host replay.
- [ORB-15630] — a before-landing review on a non-Linux claim host does not hold for Linux CodeQL that the pull request's hosted CI runs.
- [ORB-15677] — only a rule that names `hosted_check` makes that hosted check owner-owed.
- [ORB-15692] — a gate that prints several deferral kinds qualifies for host replay only when every kind's probe is refused.
- [ORB-16447] — a control on a file the reviewer's own repair changed is accepted only when the final candidate carries the declared repaired blob.
- [ORB-17043] — a broader required run that only defers the named tests stays covered by per-test `host_sandbox_test` requirements.
- [ORB-18351] — publishes UI screenshots to a permanent evidence ref and renders them in the pull request body.
- [ORB-18660] — an owner CodeQL run that reports results attaches them as `review-evidence-findings.json` and queues the held candidate for its implementer's repair instead of leaving the hold in place.
- [ORB-21765] — `handoff_land` retries its synchronous merge on the same "Base branch was modified" (HTTP 405) refusal under the same three-request ceiling as completion, instead of failing the landing.
- [ORB-22808] — removed selective before-landing review (§3.3), deprecating its four keys until 2026-12-08 and keeping its wire and persisted fields as ignored legacy fields.
- [ORB-23322] — introduced `[[completion.hold]]` risk-based completion holds for runs granted `--complete`.
- [ORB-23365] — wired `[[completion.hold]]` into `task_local_pipeline` and owner landing of claimed leaves.
- [ORB-24325] — admitted `cargo test -p <crate> --lib <test>` requirements as `host_sandbox_test` evidence for deferred library unit tests.
- [ORB-24353] — recorded `review_validate` failures as typed `review_fix_validation_failed` history events with `RecordedReviewFixValidationFailure`.
- [ORB-24656] — synthesized Linux `host_sandbox_test` requirements automatically for Bubblewrap deferrals on passing reports with no open findings.
- [ORB-24665] — avoided result and derived-log path collisions when synthesizing Bubblewrap host-sandbox requirements.
- [ORB-24940] — let `[[review.host_evidence]]` rules match task tags in addition to changed paths.
- [ORB-25096] — limited Bubblewrap deferral synthesis and holds to tests the candidate diff can reach (`BubblewrapReach`).
- [ORB-25129] — shortened review settlement comments to 12-character SHAs and omitted empty sections, keeping the full certificate in `review-gate.json`.
- [ORB-25143] — qualified the `crates/`-confined PR CI scope rule for member manifests, unowned paths and whole-workspace selections.
- [ORB-25395] — turned exhausted review-budget refusals at admission and preflight into typed `review_budget_exhausted` holds instead of run failures.
- [ORB-25562] — dropped Muse pool members whose model the owner host's account refused within the refusal window when minting after-landing review tasks.
- [ORB-26599] — read the forge when before-landing review settles on an externally merged PR, reporting the merge without blocking for a decision.
- [ORB-26606] — had the external-merge settle comment defer to `landing_push` for `accept_with_fixes` reviewer commits instead of calling them unpushed.
- [ORB-26611] — routed `landing_push` on an externally merged PR with a surviving head branch through `review_repair_after_merge`.
- [ORB-26788] — rejected contradictory `expected_failure` validation records (outcome not `failed`) when attaching `review-report.json`.
- [ORB-27415] — completion routes the exact merge-conflict (HTTP 405) refusal to its conflict path after one read confirms the same head conflicting, instead of failing the merge.
- [ORB-28591] — reconciled reviewed PR merges via one read-only forge check when `gh pr merge` fails with `unexpected end of JSON input` on an empty or truncated body.
- [ORB-14151] — supplied the workspace run whose engine-fixture failures the task never touched, cited for the `diagnostic` role's unrelated-failure case.
- [ORB-14191] — supplied the replacement report that silently dropped a failed required CodeQL run, cited for `validation_incomplete`.
- [ORB-14260] — supplied the claimed-worker case that replaced a `<workspace>` placeholder with the absolute path, cited for validation-record identity matching.
- [ORB-14360] — supplied the prose-named required record later recorded as a concrete script invocation, cited for validation-record identity matching.
- [ORB-14521] — supplied the reviewer repair that deleted a conjunct from an untouched production file, cited for mutation-target scope.
- [ORB-18099] — seeded before-landing review into PR-route workspaces at init, cited for the candidate-ref evidence example.
- [ORB-39797] — proposed the evidence rules for criteria owed to base CI.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
