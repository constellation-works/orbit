---
type: design
summary: "Spec: the task-pilot instruction reduced to its core — what the pilot judges stays in prose under a byte budget; machine-checkable rules move to prepare and apply, mode rules load on demand, cases become fixtures, and a rule is removed when no pilot crew's fixture needs it"
last_validated: 2026-12-27
title: Spec — Pilot instruction core
owner: claude
status: Accepted
feature: task-pilot
tags: [task-pilot, spec]
related_features: [task-pilot, pilot-notes, eval-harness, activity-job, 0-orbit]
related_artifacts: [ORB-33786]
created_date: 2026-12-07
---

# Spec: Pilot instruction core

The task-pilot instruction states only what a pilot must judge. A rule a machine can check lives
in prepare or apply. A fact about the implementing lane is one row of one table. A rule for one
mode or one kind of task reaches the pilot only with a partition that needs it. A case that once
went wrong is a fixture, not a paragraph. The always-loaded instruction has a byte budget that CI
enforces.

This is the first place Orbit holds a change to its own instructions to the loop its
[vision](../../0-orbit/3_vision.md#1-the-outcome) sets for every change it makes to itself:
proposed, tested against what happened, recorded, and removed when it no longer changes a
result. Automation already proposes pilot fixes. What has been missing is the test, the record
and the removal ([The standing loop](#the-standing-loop)).

**Status.** The operator approved this design on 2026-12-07 ([ORB-33786]). The fixture suite
and runner are implemented. The live baseline and later delivery steps are pending.
Every number is measured at `48960ebe0a` (agent-main,
2026-12-07) unless marked as an estimate.

## Why This Exists

`crates/orbit-core/assets/activities/task_pilot.yaml` is 1,567 lines. Its `instruction` is 979
lines, 8,705 words and 65,511 bytes; the output schema is another 9,837 bytes.

| Date | File lines |
|---|---|
| 2026-07-27 | 125 |
| 2026-09-19 | 341 |
| 2026-10-17 | 506 |
| 2026-11-06 | 1,156 |
| 2026-12-06 | 1,567 |

It is long for one reason: the instruction is the only place a pilot misjudgment gets fixed. Of
the file's 141 commits, 65 are fixes, and together they added 1,265 lines and removed 212. Each
fix adds the case that went wrong, with its exclusions, as prose (lesson L11: the case, not the
class). Nothing measures whether a sentence still changes a verdict, so nothing can be removed
safely, and nothing is.

A shortening has been tried. `886f05a22` (2026-10-24, #5901) rewrote the file for clarity and cut
108 lines net. The 86 commits since added 1,455 lines and removed 512. Shortening the text
without changing where a fix lands does not hold.

Three signs in the text show the same cause:

- **Apply already enforces it.** More than twenty rules the prose states are checked or overridden by
  `apply_task_pilot_results`, which returns a one-line error the pilot repairs in one round
  ([Rules a machine already checks](#rules-a-machine-already-checks)).
- **Mode rules are always loaded.** Re-check, repair, reply correction, CI-failure sweeps, batch
  selection and review-filed rules are about 230 lines that most partitions never use.
- **Facts are stated more than once.** The corpus-mapping rule appears three times, the
  unverified-batch rule twice, the dependency walk twice, and each field's shape in the schema,
  in Findings and again in Return.

**What it costs.** ws_orbit ran 4,939 pilot invocations in the 30 days to 2026-12-07 (375 of them
repairs, 7.6%), and the pilot scorecard counts 727 million tokens over the same window. The
instruction is about 16,000 tokens (estimate, four bytes a token) and is resent with every model
request of a run; at the measured 11 tool calls a run that is roughly 190,000 prompt tokens, about
a third of the average Haiku pilot prompt (estimate: one request a tool call is assumed, and
cached reads cost less than fresh ones). The pilot runs on the cheapest crews (Haiku, Luna, Muse
Spark), the models least able to hold 8,700 words of exceptions in mind.

## The core

Per task the pilot returns four things:

1. **A lock footprint**: the selectors the change will create, modify or delete.
2. **A disposition**: who can perform the deliverable (`selectors`, `verified_no_diff`,
   `host_operational`).
3. **A complexity tier** with its confidence and gaps.
4. **Findings**: typed reasons the task cannot be delivered as written.

The 18 acceptance-criteria checks are one question asked of each criterion: *can this lane, on
this host, with these tools and this authority, meet and prove the criterion as written against
the pinned source?* A criterion fails on one of five resources, and each resource has its field:

| Resource | A "no" means | Field |
|---|---|---|
| Tools | the lane lacks the tool, or the transport named does not carry it | `utility_warnings` (holds); operator tools in `operator_tool_classifications` |
| Host | only one OS, the owner's machine or the deployed build can evidence it | `required_os`, `required_machine`, `post_deploy` |
| Authority | it needs an owner or operator act or record | `utility_warnings` (holds) |
| Code contract | the pinned source lacks or contradicts what it names | `utility_warnings` (holds) when absent and not this task's to add; `contract_conflicts` when contrary |
| Not yet true | it waits on a task, an instant, a verdict or a decision | `blocked_by`, `start_prerequisites`, `adr_conflicts`, `utility_warnings` (holds) |

The instruction opens with the four products and this question. Everything after is the evidence
a verdict needs and the cases where the plain reading is wrong.

## Where each rule goes

A rule goes to the first place that can hold it:

1. **Code**: prepare computes it or apply checks it. The instruction says nothing, or one line.
2. **Kept judgment**: stated once, in the compact form below. Two shapes keep it compact: lane
   facts are rows of [one table](#lane-facts), and mode rules are
   [conditional sections](#conditional-sections).
3. **Cut**: a duplicate, a rule about a field the host ignores, or an example no fixture shows to
   matter.

### By section

Line counts are the current instruction's. An origin is the task or pull request whose commit
last shaped the lines (`git blame`), which is not always the first to state the rule.

| Section | Lines | Origin | Goes to |
|---|---|---|---|
| Preamble | 13 | #5901 | Kept. It already names the four products |
| Hard rules | 25 | #5901, ORB-23134, ORB-20164, ORB-26981 | Kept in 4 lines. The write bans are enforced by `fsProfile: reviewer` and the 53-entry `tool_disallow_list`; one line says the lane is read-only and refuses writes. The batch-lookup allowance moves to the batch section |
| Procedure | 22 | ORB-24092 | Kept, 10 lines |
| Comment-led duplicate check | 28 | ORB-20164, ORB-24092 | Kept, 6 lines: show only the exact ids a comment names as duplicate or canonical; a comment is a lead, not proof; an unreadable lead holds |
| Selector rules | 228 | 18 commits | Split, see [Footprint](#footprint) |
| Dispositions | 51 | #5901, ORB-30104, ORB-26836, ORB-21841 | Kept, 12 lines. The corpus-mapping paragraph (17 lines, ORB-30104) becomes a conditional section; apply owns the `no-diff-expected` tag (`no_diff.rs:136-157`) |
| Acceptance-criteria checks | 330 | 19 commits | One table, see [The criteria table](#the-criteria-table) |
| Assessment | 49 | #5901, ORB-20164, ORB-22153, ORB-24090, ORB-23134 | Kept, 16 lines. The unverified-batch rule is stated once, in the batch section |
| Findings | 82 | #5901, ORB-23255, ORB-19635, ORB-22616, ORB-32057 and five more | Kept, 30 lines: what each field means and the hold rule. Shapes stay in the schema only. Undecided consequential decisions stay (18 lines to 6); apply also marks them (`attach_undecided_consequential_decisions` in `consequential/mod.rs`) |
| CI-failure sweeps | 19 | #5901 | Conditional section |
| Re-check mode | 38 | ORB-22085, ORB-22888 | Conditional section |
| Repair attempt | 11 | ORB-20386 | Conditional section |
| Return | 83 | 22 commits | Kept: the envelope example, 34 lines. Cut: `recommended_crew` guidance (ORB-24698), shape reminders the schema states, and the notes paragraph (ORB-29588), which the appended `Pilot notes` section already states (`render_pilot_notes`, `crates/orbit-types/src/workflow/pilot_note.rs:149`). Reply correction (18 lines) becomes a conditional section |

### Rules a machine already checks

Paths are under `crates/orbit-core/src/app/task/pilot/`. "Rejects" means apply returns the task
to the pilot once with a one-line `validation_errors` message.

| Rule in the prose today | Where the code holds it | Instruction keeps |
|---|---|---|
| Report `observed_revision` and `observed_tree` from the checkout | Rejects the partition: `apply/partition.rs:160-170` | One line in Procedure |
| A selector exists at the pinned source, is canonical, is not repeated | Rejects: `assessment/selectors.rs:246-282`, `:187-192` | "The anchor exists at `source_revision`" |
| Empty footprint only with `verified_no_diff` or `host_operational`, and then `evidence` | Rejects: `assessment/selectors.rs:44-66` | Nothing beyond the disposition list |
| Keep creation grants; keep `required_existing_selectors` | Re-adds or rejects: `apply/scope.rs:114-134`, `:171-187` | Conditional section, 6 lines |
| Review-filed: record dropped evidence | Re-adds an unrecorded drop: `apply/scope.rs:135-170` | Conditional section |
| Do not return `context_files_before` | Overwritten: `apply/assess.rs:208-211` | Nothing |
| Never write `mode` or `prior_assessment_id` | Overwritten: `recheck.rs:586-600` | Nothing |
| A task at `xhard` keeps the tier | Overridden: `attachment_budget.rs:42-53` | Nothing |
| Apply adds `no-diff-expected` | `no_diff.rs:136-157` | Nothing |
| Corpus mapping: do not rediscover or warn | Drops the warning: `corpus_mapping.rs:105-128` | Conditional section, 4 lines |
| Comment-hygiene batch selectors, order, caps | Rejects: `comment_hygiene/apply.rs:12-152`; stamps the hold itself: `:157-222` | Batch section, `ready` case only |
| Operator-tool mention left out holds as `invoke` | Fail-safe: `admission/backlog/handoff.rs` | One table row |
| `required_os` token list, cfg-gate and guide-gate evidence | Rejects: `assessment/host_requirements.rs:171-260`, `cfg_gate.rs:44-115`, `guide_gate.rs:44-130` | One table row; the error names the token list |
| `required_machine` names the owner; an owner-host criterion needs an entry | Rejects: `assessment/host_requirements.rs` | One table row |
| `post_deploy` shape; not also in `required_os` or `required_machine` | Rejects: `post_deploy.rs:94-161` | One table row |
| `contract_conflicts`, `start_prerequisites`, `adr_conflicts` and warning shapes; no `holds_promotion` on a conflict | Rejects: `assessment/recommendations.rs:146-266` | Nothing beyond the schema |
| Rejected or archived named step | Apply attaches the conflict: `named_step.rs:93-135` | One line: such a task is never a `blocked_by` |
| Never the task's own id in `blocked_by` | Dropped: `blockers.rs:213-262` | Nothing |
| `unassessed` needs `evidence_gaps` | Rejects: `assessment/recommendations.rs` | Kept, it is the judgment itself |
| Re-check: one verdict per holding finding | Rejects: `recheck.rs:481-559` | Conditional section |
| Notes: four at most, 1 KiB each | Drops the note: `note.rs:36-110` | Nothing |
| False artifact and browser-tool warnings; multi-host manual QA | Dropped or added: `validation_tool/sign_off.rs` (`drop_false_artifact_warnings`), `ui_qa.rs:23-40`, `:135-184` | Lane-table rows |

One rule exists only in code and should gain a line: an assessed tier with `high` confidence and
non-empty `evidence_gaps` is rejected (`recommendations.rs:140`). The prose implies it and the
repair round pays for the gap.

### Rules to move to code

Each follows the pattern `operator_tool_candidates` set (ORB-21291): prepare finds the mention
deterministically, the pilot classifies it, and a mention left unclassified holds.

| Rule | Origin | Today | Proposed |
|---|---|---|---|
| Sandboxed Git metadata writes | ORB-32231 | The pilot classifies the instruction, and apply turns its typed finding into a host-operation hold. A change to the fingerprinted rule requires reassessment. | Prepare lists each Git-write instruction it finds in the description and criteria (`git rebase`, `reset`, `checkout --`, `clean`, `worktree add` or `remove`) as a candidate. The pilot classifies it `directs` (the implementer must write the task checkout's metadata) or `subject` (the change is about that code, or it runs in a disposable repository). `directs`, or no answer, holds |
| Stable-tier breaking change needs sign-off (22 lines) | ORB-31403 | Tagged `stable-tier-breaking` tasks now receive a deterministic admission hold (`PilotAdmissionHold::StableTierBreaking`); untagged prose-only declarations stay pilot-judged | Prepare reports the `stable-tier-breaking` tag and the ids of operator-authored comments. The pilot answers whether one of them approves this change, or why the change is not breaking. No answer holds. A breaking change declared only in the description stays the pilot's to raise |
| Comment-hygiene `empty` and `hold` batches (12 lines) | ORB-26787 | Pilot must return exactly what the host already decided, or be rejected | The host settles both without a model verdict. The pilot sees only `ready` |
| `recommended_crew` (8 lines, 1 schema field) | ORB-24698 | Never selects a crew; shown in the comment summary only (`crates/orbit-types/src/task/pilot_summary.rs:45-57`) | Remove the field and its prose; the summary stops depending on it |
| `symbol:` kind list and "the name occurs in the file" (5 lines) | #6542 | Syntax only is checked (`crates/orbit-common/src/fs/selector.rs:133-167`) | Apply rejects an unknown kind and a name absent from the file at the pinned source; the instruction keeps the form and when to use `file:` |
| Parent module declaration (9 lines) | ORB-20913 | Prose only | Candidate, only if its fixture fails without the prose: prepare adds the declaration file of a granted Rust creation target to `required_existing_selectors` |

### Footprint

The 228 lines of Selector rules hold four different things.

| Part | Lines | Origin | Goes to |
|---|---|---|---|
| What a footprint is; evidence-derived targets; read-only context omitted; granularity; existence | 45 | #5901, #6542, ORB-23134 | Kept, about 25 lines |
| Companions: derived files, unit-test ratchet, handwritten fixtures, workspace rules, registration wiring, parent module | 55 | ORB-20294, ORB-19935, ORB-20913, #5901 | Kept as one rule, about 8 lines: a companion is a file the change necessarily alters (a derived output, a declaration or registration site, a hand-kept expectation); declare it only with `path:line` evidence of the dependency, cite it in the rationale, and read the workspace guide's companion rules. Orbit's own kinds (the unit-test identity baseline) belong with Orbit's other companion rules in `docs/agents/code-rules.md`, where the workspace-rules line already sends the pilot |
| Bounded Rust moves, with a worked example | 32 | ORB-29209 | Kept, about 6 lines, language-neutral: when call-site companions cannot be listed, a `dir:` bound is allowed only where evidence confines all of them to it and the lock configuration protects it; otherwise hold |
| Creation grants and required existing targets | 33 | ORB-28645, ORB-29756, 5cdbd62a0 | Conditional section; apply enforces both |
| Worker-selected, comment-hygiene and oldest-first batches | 79 | ORB-26787, ORB-22644 | Conditional section |
| Review-filed tasks | 12 | ORB-23134 | Conditional section |

### The criteria table

The 330 lines become the question above, the lane table below and this table, each row a
sentence or two in the instruction. "Holds" is whether the finding holds promotion.

| Check today | Lines | Origin | Resource | Field | Holds | What stays |
|---|---|---|---|---|---|---|
| Sandboxed Git metadata writes | 29 | ORB-32231 | Tools | candidate answer | yes | Lane row; host candidates |
| Tool feasibility | 12 | #5901 | Tools | `utility_warnings` | yes | Row: a tool absent from the lane and never declared, or a transport that does not carry it. Never advise widening a surface. A criterion expecting a refusal is not infeasible |
| Auto-task definitions | 11 | ORB-40579, ORB-44526 | Authority | `utility_warnings` | yes | Row: writing or changing a live workspace auto-task definition (under `.orbit/auto_tasks/` or through `orbit.auto_task`, including a named prompt or template) is outside the implementation lane even when no tool is named; editing repository-tracked shipped assets (`assets/auto_tasks/*.yaml` defaults and related body-history/doc files) is ordinary file-edit work and does not hold |
| Manual dashboard QA | 18 | ORB-30141, ORB-30758, ORB-30807, ORB-30840 | Tools, Authority | `utility_warnings` | yes | Lane rows; one row: a person must judge by eye |
| Evidence reachability | 16 | ORB-22621, ORB-25669 | Authority | `utility_warnings` | yes | Row: evidence only the owner or an operator can produce; do not accept logs or follower data in its place |
| Hard timing criteria | 21 | ORB-25669 | Tools | `utility_warnings` | yes | Row, about 50 words: the brief names the fixture or seed, exact commands, baseline and candidate revisions, an unchanged-build control and a bound its spread supports, and a lane that can run it |
| Operator-only tool mentions | 9 | ORB-21291 | Authority | `operator_tool_classifications` | yes for `invoke` | Row |
| Owner sign-off | 36 | #9025, ORB-31403 | Authority | `utility_warnings` | yes | Lane row (`orbit.decision.submit` is operator-only); row: a criterion needs a recorded sign-off. Stable-tier hold moves to code |
| Contract existence | 46 | ORB-19052, ORB-28618, ORB-30139 | Code contract | `utility_warnings` | yes | Row plus one shared note: check the definition at the pinned source, not a name; walk recorded predecessors once; an unfinished predecessor that explicitly supplies the contract gates execution and raises nothing |
| Contract contradiction | 16 | ORB-21012, ORB-28618 | Code contract | `contract_conflicts` | always | Row; shares the predecessor note |
| Rejected named step | 19 | ORB-30139 | Not yet true | `contract_conflicts` | always | One line; apply attaches it |
| Artifacts | 5 | #5901 | Tools | none | no | Lane row |
| Friction criteria | 4 | #5901 | Authority | none | no | Lane row |
| Native OS | 29 | #5901, ORB-17996, ORB-24982 | Host | `required_os` | routes | Row: a criterion that needs execution on one OS; cite the OS word in the criterion or one verified `cfg` gate. Several OSes: recommend separate tasks |
| Repository-required validation | 17 | ORB-24982, ORB-28557 | Host | `required_os` | routes | Row: a tag-triggered CodeQL run only Linux can produce, with both guide lines cited, unless a route hands the evidence to the owner |
| Sandbox deferral | 7 | #5901 | Host | `utility_warnings` | yes | Row |
| Owner machine | 15 | ORB-21398, ORB-22621 | Host | `required_machine` | routes | Row: evidence the claimed-workspace bridge cannot reach; routing grants no authority |
| Post-deploy | 8 | #5901 | Host | `post_deploy` | no | Row: only the deployed build can evidence it; a measurement the candidate can repeat is ordinary |
| UI | 4 | #5901 | none | `user_facing_ui` | no | Row |

The paragraph that opens the section today stays as the table's first rule: record a host finding
only when the criterion cannot be met anywhere else; a platform mention, a cross-compilation
target, a mocked check or a test of another OS's refusal needs no host.

### Lane facts

Six of the checks are not judgment. They are facts about the implementing lane that the prose
restates case by case. They become one table in the instruction:

| The lane | So |
|---|---|
| has a read-only `.git`; the pipeline's `sync_base` rebases | an instruction to write the task checkout's Git metadata cannot be met |
| reaches manual UI checks through the host's browser kit, on one host | manual dashboard QA is feasible; QA across two real hosts is not |
| may list, show and raise decisions, never submit one | it cannot record an owner sign-off |
| can always attach screenshots and task artifacts | never report them as infeasible |
| never sees its merge | "resolved with the merge sha" is the owner's obligation, not a gap |
| skips tests that need a nested sandbox | the claim-host replay is the evidence for such a test |

The table is static text first. It moves into `implementation_lane` input only when a workspace's
lane is seen to differ from it; none does today.

### Conditional sections

A section is appended to the prompt only when its condition matches the run. The mechanism is
not the pilot's own: [instruction sections](../../activity-job/specs/instruction-sections.md)
defines it for every agent activity, and the pilot is its first user. Each row below is a mode
of `task_pilot`, with a condition over the activity's input and the partition's tasks. Batch
selection is delivered as two sections with the same condition; the other rows are one each.

| Section | Condition prepare can see | Bytes today |
|---|---|---|
| Re-check mode | the partition carries `rechecks` | 2,167 |
| Repair attempt | `repair_attempt` is true | 652 |
| Reply correction | `response_correction` is set | 1,436 |
| CI-failure sweep | a task is tagged `ci-failure-sweep` | 1,064 |
| Batch selection | a task carries a comment-hygiene batch or an `auto-task:` tag | 5,859 |
| Review-filed tasks | a task carries one of the five review-finding tags (`REVIEW_FINDING_TAGS`) | 853 |
| Creation grants | the partition carries `context_creation_selectors` or `required_existing_selectors` | 1,614 |
| Agent corpus mapping | the partition carries `agent_corpus_mappings` | 1,129 |

A section adds rules; it never overrides the core. Each has its own byte budget. Batch selection
is over it today; about 900 of its bytes are the `empty` and `hold` cases that move to code in
step 2, leaving an estimated 4,959 bytes. In step 3 split the remaining batch text at a rule
boundary into two consecutive files, each measured at no more than 4,000 bytes. Both use the
same batch condition and load together in the original order. Move the remaining rules verbatim,
including the batch-lookup allowance and unverified-batch rule; do not drop or weaken rules to
fit. The fixture suite compares the old and migrated instructions on every pilot crew and permits
no regression. If the measured files do not fit or a fixture regresses, repair the split or
return the rule to code before landing; compression belongs to the later rewrite.

## Examples

An example stays in the instruction only when its fixture shows it changes a verdict: the fixture
is run with and without the example, three times a pilot crew, and the example stays if removing
it flips the expected verdict in two of three runs for any crew. Every other example becomes a
fixture case and leaves the prose. The envelope in Return stays without a test: it fixes the
output form, and one worked example of form is the rule (STD-11 §R13, applied by analogy).

Today's inline examples are the two Git-rebase cases (ORB-32231), the bounded-move case
(ORB-29209), the audit-rescan case (ORB-22621) and the parity-audit case (#5901).

## Size budget and the order of a fix

**Budget.** The always-loaded instruction is at most 20,000 bytes (65,511 today), and each
conditional section at most 4,000. A script in `scripts/` fails CI over either limit, the same
way `check-history-note-size.sh` bounds history notes. This is STD-08 §R3 applied to the
instruction: context an agent rereads has a fixed upper size.

**Order of a fix.** A pilot misjudgment is fixed in the first of these that can hold it:

1. a check in apply, or a candidate prepare derives, when a machine can see the case;
2. a lane-table row or a line in a conditional section, when it is a fact or a mode rule;
3. a fixture case, always;
4. a line of core prose, only when the fixture fails without it, and inside the budget.

The automation that writes pilot fixes follows the same order: the friction-curation brief and
the `pilot-block-patterns` auto-task. This rule is recorded as a decision
([4_decisions.md](../4_decisions.md#a-pilot-fix-lands-in-code-or-a-fixture-before-prose)); the
budget makes it bite, because a fix that adds prose must remove prose.

## The standing loop

The sections above reduce the instruction once. These three rules keep it reduced, and keep it
fitted as the pilot crews' models change. All three use one tool, the
[origin-case fixture suite](#origin-case-fixtures).

| When | What runs | What it decides |
|---|---|---|
| The instruction or a section changes, by a person or by automation | The suite on the old and the new text, every pilot crew | The change lands only with no regression |
| A pilot crew is added, or a crew's model changes | The suite on that crew | A result for each case, recorded for the operator. The pool stays the operator's to set |
| The same event, afterwards | Each prose rule's case, run on every crew with the rule removed | A rule whose case passes without it in all three runs on every crew is removed |

**Removal.** The third row is what the instruction has never had. A better model needs fewer
rules, so the instruction should shrink when a model improves, and today it can only grow. A
rule removed this way keeps its fixture; if a later model fails the case, the suite says so and
the rule returns by the [order of a fix](#size-budget-and-the-order-of-a-fix).

**The record.** Each suite run is stored as an artifact on the task that made the change: the
instruction's digest, the result of each case for each crew, and the prompt bytes and tokens of
each run. Each fixture names the rule it guards and the task that first reported the case. For
any line of the instruction, the record then answers three questions: which case it is there
for, which crews still need it, and what it costs to send.

**Who proposes.** Today a person, the friction-curation brief or the `pilot-block-patterns`
auto-task proposes a pilot fix, and nothing tests it. Under this design every proposer passes
the same suite, and the change lands through the ordinary task loop. Automation that proposes a
removal, or runs the third row unprompted when a model changes, is a later step and is not
designed here.

The removal rule is recorded as a decision
([4_decisions.md](../4_decisions.md#a-pilot-rule-stays-only-while-a-fixture-needs-it)).

## Evidence

The brief for this design proposed replaying past pilot verdicts through both instructions. This
spec recommends two other measures and names replay as the alternative it sets aside. A replay
needs each task as it stood when it was piloted, and the stored task has since been changed by the
pilot's own result and by people; an instruction that only repeats what the old one already wrote
into the task would score well. Whether the task text at pilot time can be rebuilt from the sealed
assessment was not checked.

### Origin-case fixtures

One fixture for each fix that added a rule: a small pinned tree, a task record, and the expected
verdict as assertions on fields (holds or not, which field, which disposition), never on wording.
About 40 to start, one per origin task named in the tables above.

- **Run**: three times for each pilot crew, on the old and the new instruction; about 720 pilot
  runs for 40 cases and three crews. It runs on the box when the instruction changes, not in pull
  request CI, because it calls models.
- **A case passes** for an instruction when two of three runs give the expected verdict.
- **Regression**: any case the old instruction passes and the new one fails, for any crew. None
  is allowed; the rule comes back or moves to code.
- **Also learned**: a case the old instruction fails is a rule that does not work today. Its
  prose is cut and its fix moves to code.

The suite is also what makes a later removal safe, which is what the 2026-10-24 shortening lacked.
The suite uses a [standalone pilot job](../4_decisions.md#origin-fixtures-use-a-standalone-pilot-job).
The [contributor guide](../../../development/validation-and-ci.md#pilot-origin-fixtures) gives the
baseline and comparison commands.

### Paired shadow run

For the one step that rewrites the core, both instructions pilot the same live partitions. Only
the old result is applied. The new result is validated by apply without being persisted, and
sealed as `pilot/shadow-<operation-id>.json`.

- **Sample**: 1,000 full assessments, about six days of ws_orbit at the measured 174 a day. At the
  measured 8.5% hold rate that is about 85 holds in the old arm.
- **Noise floor**: for 200 of those assessments the old instruction runs a second time. Two runs
  of the same instruction disagree; every threshold is measured against that.
- **Regression**, any one of:
  - disposition disagreement with the old arm more than 2 points above the floor;
  - of the old arm's holds that triage later confirms, the new arm kept a share more than 3
    points below what the second old run kept;
  - holds only the new arm raises, on more than 2 points more assessments than the floor;
  - tier agreement with the old arm more than 3 points below the floor;
  - selector recall against the files the delivered change touched more than 1 point below the
    old arm's on the same tasks;
  - a validation-failure rate above the old arm's (7.6% over the last 30 days).
- Every disposition disagreement and every lost hold is read, not only counted.

The thresholds are starting values to be confirmed against the first noise-floor run. Selector
precision and tier calibration favour the old arm, whose footprint and tier the delivered change
ran under, so recall and agreement are used instead.

## Cost

- **Size.** 65,511 bytes to at most 20,000 always loaded, about 30%. With every
  conditional section at today's size a partition would load about 35,000; none needs them all.
- **Rules reduced that a past fix added.** Each is a risk the fixtures must clear:

  | Rule | Origin | From | To |
  |---|---|---|---|
  | Hard-timing protocol checklist | ORB-25669 | 21 lines | one row, about 50 words |
  | Bounded Rust moves and example | ORB-29209 | 32 lines | about 6 lines |
  | Companion kinds: unit-test ratchet, handwritten fixtures, parent module, registration wiring | ORB-20294, ORB-19935, ORB-20913 | 43 lines | one rule, about 8 lines |
  | Contract existence | ORB-19052, ORB-28618 | 46 lines | a row and a shared note, about 12 lines |
  | Manual dashboard QA | ORB-30141, ORB-30758, ORB-30807, ORB-30840 | 18 lines | two lane rows and one row |
  | Git metadata writes and examples | ORB-32231 | 29 lines | a lane row and host candidates |
  | Stable-tier sign-off | ORB-31403 | 22 lines | host candidate |
  | Rejected named step | ORB-30139 | 19 lines | one line; apply attaches it |
  | Undecided consequential decisions | ORB-23255 | 18 lines | about 6 lines |

- **Rule dropped.** `recommended_crew` guidance (ORB-24698), with its field. Nothing else is
  dropped; the rest is moved or compressed.
- **Evidence.** The paired run doubles pilot spend for about six days, and the fixture suite is
  about 720 pilot runs each time the instruction changes.
- **Standing loop.** A crew added or changed costs one suite run on that crew (about 120 runs)
  and one removal pass: three runs a crew for each rule that still has prose. The number of such
  rules is not known until the core is rewritten.
- **Build.** A fixture runner, a validate-only path in apply, the section mechanism in prepare
  and the host, three candidate derivations and one size gate.
- **Expected gain, unproven.** Fewer prompt tokens is arithmetic. That cheap pilot crews judge
  better and need fewer repairs on a shorter instruction is a hypothesis; the paired run tests it
  and the design does not depend on it.

## Delivery order

Each step lands and is seen stable before the next is filed.

1. The fixture suite and its runner (done); baseline the current instruction (pending).
2. The moves to code, one task each. The instruction loses only the lines each replaces.
3. Conditional sections, moved verbatim (batch selection split into two bounded files), on the
   [instruction sections mechanism](../../activity-job/specs/instruction-sections.md#4-first-user-the-task-pilot).
   The fixtures decide.
4. The core rewritten to the forms above, under the budget. Fixtures, then the paired run, then
   the switch.
5. The always-loaded instruction's size gate, and the order-of-a-fix rule in the two automation
   briefs. The section size gate and catalog bound land in step 3.
6. The removal pass, run by hand at the next change of a pilot crew's model.

## Not checked

- No code was run and no instruction was rewritten; byte counts for kept parts are budgets.
- Whether the output schema is sent to the model with each request.
- Whether the host can see every condition in [Conditional sections](#conditional-sections)
  before the prompt is rendered; only the `Pilot notes` and tag-instruction paths were read.
- The request-per-tool-call assumption behind the token estimate.
- `missed_scope_blocks` is unmeasured on the scorecard, so no threshold uses it.
- Blame names the last commit to touch a line. An origin in a table may be a later edit of an
  older rule.
- The instruction also serves other workspaces; every measurement here is ws_orbit's.
- How often a pilot crew's model changes, and whether a past change made any rule unnecessary.
  The removal rule rests on the vision's premise, not on a measured case.
- Whether three passes in three runs is a safe bar for removing a rule that guards a rare case.

## Task References

- [ORB-33786] — this design.
- ORB-17996, ORB-19052, ORB-19635, ORB-19935, ORB-20164, ORB-20294, ORB-20386, ORB-20913,
  ORB-21012, ORB-21291, ORB-21398, ORB-21841, ORB-22085, ORB-22153, ORB-22616, ORB-22621,
  ORB-22644, ORB-22888, ORB-23134, ORB-23255, ORB-24090, ORB-24092, ORB-24698, ORB-24982,
  ORB-25669, ORB-26787, ORB-26836, ORB-26981, ORB-28557, ORB-28618, ORB-28645, ORB-29209,
  ORB-29588, ORB-29756, ORB-30104, ORB-30139, ORB-30141, ORB-30758, ORB-30807, ORB-30840,
  ORB-31403, ORB-32057, ORB-32231, ORB-40579 — the fixes whose rules this spec sorts.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
