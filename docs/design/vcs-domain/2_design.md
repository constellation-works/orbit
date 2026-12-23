---
title: "VCS domains — Design"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-21
status: Accepted
feature: vcs-domain
doc_role: design
summary: "Define the ten automation VCS subjects, where each remaining module goes, which direct dependencies are allowed and who may land."
tags: [vcs-domain]
---

# VCS domains — Design

Use the domain name to locate behavior, the owning type to discover operations and its constructor to see dependencies. A parent decides which parts of its children callers may use.

- [Approved scope](#approved-scope)
- [Directory map](#directory-map)
  - [Where the remaining modules go](#where-the-remaining-modules-go)
- [Allowed dependencies](#allowed-dependencies)
  - [Breaking the two cycles](#breaking-the-two-cycles)
- [Public interfaces](#public-interfaces)
- [Construction and injection](#construction-and-injection)
  - [Assembling a resumed completion](#assembling-a-resumed-completion)
- [Two execution paths](#two-execution-paths)
  - [Landing routes](#landing-routes)
- [Proposed Rust rules](#proposed-rust-rules)
- [Acceptance and compatibility](#acceptance-and-compatibility)
- [Concerns and honest limitations](#concerns-and-honest-limitations)

For reusable examples, see [module hierarchy](../../design-patterns/module_hierarchy.md), [dependency injection](../../design-patterns/dependency_injection.md) and [composition root](../../design-patterns/composition_root.md).

## Approved scope

The owner approved this design with a reduced scope on 2026-12-21 ([ORB-39838]). Seven version control tasks had landed by then, from [ORB-39847] to [ORB-39853]. These remain, in order:

| Task | What it changes |
| --- | --- |
| [ORB-39854] | Moves `landing` under `delivery` and removes direct Git calls from both |
| [ORB-39855] | Gives completion its two readers and nothing wider, and moves `completion_hold` under `delivery` |
| Placement, a new task after [ORB-39855] | Moves the [remaining modules](#where-the-remaining-modules-go) and breaks the [two cycles](#breaking-the-two-cycles) |
| [ORB-39856] | Turns the [dependency table](#allowed-dependencies) into guard rows that fail on a forbidden import |

Land one before starting the next. Stacked branches conflicted after every squash merge in the earlier tasks. The [run execution design](../run-execution/2_design.md#what-was-dropped) lists the work that was dropped.

## Directory map

A subject is a directory with one owner and one set of allowed imports. There are ten. All of them stay under `executor/automation/vcs`.

| Subject | Owns |
| --- | --- |
| `git` | Commands, fetches, timeouts, remote probes and the Git ports |
| `operations` | Private operation names, the driver that runs them, retries, quota and deadlines |
| `pr` | The PR read model, publication and merge policy |
| `worktree` | Checkout setup, identity, integration and cleanup |
| `validation` | Commands, evidence, baseline comparison and judgment |
| `commit` | Turning an implementer's work into a commit: scope, message, authorship, attempt results and retry lineage |
| `checks` | Reading, classifying and rerunning hosted checks |
| `candidate` | The exact revision being delivered: claim, resume, freshness, publication and repair |
| `review` | Pure decisions from recorded facts |
| `delivery` | Opening, completing and landing a PR, landing locally, base refresh and failure handoff |

A scan of `ff30cf1259` found about 29,600 of 81,400 production lines outside the first eight subjects. The largest parts are `checks` (8,000), `commit` (7,300), `landing` (4,500) and `failure` (3,100).

- **`checks` is its own subject.** It uses Git to find which paths changed and where a base stands. `pr` may not use Git, so `checks` cannot sit inside it.
- **`commit` is its own subject.** `git` runs commands. `commit` decides what goes into one, which needs task and attempt facts that `git` must not know.

### Where the remaining modules go

| Module at the root today | Goes to |
| --- | --- |
| `failure`, `base`, `unmet_criteria`, `interrupted_review` | `delivery` |
| `absorbed`, `light_delivery`, and `resume` except its two lineage functions | `candidate` |
| `handoff`, `conventions` except its freshness list, `forge_text`, `delivery_marker`, `attribution`, `retry_lineage`, and the two lineage functions from `resume` | `commit` |
| `completion_deadline` | `operations` |
| `remote_probe` | `git` |

`landing` moved in [ORB-39854] and `completion_hold` in [ORB-39855]. The placement task has moved all the others. `conventions` is now `commit::convention`, because the naming rule asks for the singular. In particular, `completion_deadline`, `handoff` and `retry_lineage` must not go into `delivery`. `operations`, `candidate` and `commit` use them, and none of those may import `delivery`.

These stay at the root as **entry points** for Core, the action dispatcher and the job executor: `admission`, `cleanup`, `deferral_probe`, `deferred_sandbox`, `owed_criteria`, `review_gate` and `review_skip`. An entry point may use any subject. No subject may import one. Three modules did: `base/refresh.rs`, `failure/ownership.rs` and `failure/review_gate.rs` called `review_gate` for `git::revision`, `uncommitted_paths` and `commit_reviewer_repairs`. The last two are now in `commit`, with `commits_between`, which `commit_reviewer_repairs` uses. `review_gate` re-exports all three.

A path that moves can drop out of the operator's completion hold rules, which match by path. Each PR that moves files checks those rules and reports any path that needs updating.

### What the current modules do

The [Core forge transport](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/transport.rs) selects a quota class for each operation, sends GitHub requests and decodes JSON ([ORB-39849]). The [PR domain](../../../crates/orbit-engine/src/executor/automation/vcs/pr/mod.rs) interprets those values, checks identity and selects a permitted merge strategy. [Delivery](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/mod.rs) owns polling, gates, repair and settlement.

[VCS review](../../../crates/orbit-engine/src/executor/automation/vcs/review/mod.rs) evaluates immutable observations ([ORB-39853]). The public [review gate](../../../crates/orbit-engine/src/executor/automation/vcs/review_gate.rs) still performs Git operations for Core. The separate [automation action](../../../crates/orbit-engine/src/executor/automation/review/mod.rs) normalizes verdict spellings. Core decides who can review and records the verdict.

For example, a reviewer settles head `H` on base `B`. Before opening the PR, delivery reads the checkout and passes both commits to the gate. A different head or a changed pinned base requires a fresh review. Only validation records for this run and both commits can describe the change. During completion a missing reported head cannot satisfy the pin. An owed check that has yet to succeed explicitly can keep delivery waiting even on a mergeable PR. Delivery still checks publication identity, applies its deadline and enforces the merge condition at dispatch.

The [mapped skip decision](../../../crates/orbit-engine/src/executor/automation/vcs/review/light_delivery.rs) can request a guard for one base, head, tag and path. Its caller runs the guard and returns the outcome to that request. The same separation applies to sandbox probes and interrupted repairs. Candidate recovery locates the preserved commit and does not recheck deferred commands. [Candidate replay](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/replay.rs), reached from validation, rechecks them against the current gates.

The [identifier](../../../crates/orbit-engine/src/executor/automation/vcs/operations/identifier.rs) and [attribution](../../../crates/orbit-engine/src/executor/automation/vcs/operations/attribution.rs) values now stand alone ([ORB-39847]). The private [dispatch adapter](../../../crates/orbit-engine/src/executor/automation/vcs/operations/dispatch.rs) parses the wire label once per dispatch and routes a recognized operation inside the existing quota scope. A final-pass read can spend the delivery reserve while remaining a read.

The [operations module](../../../crates/orbit-engine/src/executor/automation/vcs/operations/mod.rs) also holds the driver behind those names: provider commands, hosted-check reads, push retries, quota and refusal codes. The Core forge adapter and older hosts share its [PR wire protocol](../../../crates/orbit-engine/src/executor/automation/vcs/operations/pr/mod.rs). An earlier draft reduced `operations` to its two value modules. That would move about 11,000 lines with no defect behind it, so the driver stays.

The [core Git adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) now resolves commit IDs and reads raw status through `git::Reader` ([ORB-39848]). Its branch writer checks the bound run before publication and immediately before each attempt. For example, if a run is cancelled while the engine checks a refused push, the next attempt stops before spawning Git. The [retry policy](../../../crates/orbit-engine/src/executor/automation/vcs/operations/push_retry.rs) still owns lease checks and confirmation. Both the adapter and the remaining engine callers use the same [supervised Git commands](../../../crates/orbit-exec/src/git/mod.rs). Candidate and evidence refs still use the private operation route.

For a local commit the [index](../../../crates/orbit-engine/src/executor/automation/vcs/commit/git_ops.rs) borrows a `git::IndexWriter` ([ORB-39848]). It supplies exact additions, removals and commit metadata. A [rebase](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/freshness/rebase.rs) borrows a separate `git::Rewriter` for the rewrite and any authorized reset or abort. The host checks the executing target at admission and at each write. The original batch can still supply the task list on a resumed run. Standalone recovery outside the commit action and reviewer repairs retain their existing drivers.

[Admission](../../../crates/orbit-engine/src/executor/automation/vcs/admission/mod.rs) verifies [dependency delivery](../../../crates/orbit-engine/src/executor/automation/vcs/admission/dependency_delivery.rs) against the exact commit [setup](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/setup.rs) will check out. [`worktree::Checkout`](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/checkout.rs) wraps a `git::ReadView` for one path. [Branch publication](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/publication.rs) uses it to read the branch again after reconciling a moved remote. The [cleanup adapter](../../../crates/orbit-engine/src/executor/automation/vcs/cleanup.rs) supplies host target ownership to [`worktree::gc::Collector`](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/gc/collector.rs), which retains the collection checks.

[Local delivery](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/local.rs) decides whether the batch may land and records attribution. [Worktree](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/merge.rs) prepares the checkout and integrates the candidate through [`git::Integration`](../../../crates/orbit-engine/src/executor/automation/vcs/git/integration.rs). [Handoff landing](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/landing/local.rs) records its own intent before a fast-forward. All hosts, including fixtures, must grant integration explicitly before that intent. When a batch requires PR review, `Batch::verify_contained` checks whether the synchronized base already contains it. Only `Batch::integrate` accepts the callback that records landing intent. If a rebase or remote merge fails and Git or the host refuses the abort, report both failures and identify the checkout to inspect. Preserve the original timeout when applicable. The [dependency guard](../../../scripts/architecture/check-dependency-direction.sh) restricts worktree to Git among VCS siblings.

The [candidate workflow](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/mod.rs) now owns claim observation and handoff, resume, freshness, validation, branch publication and proof of source repair ([ORB-39852]). [Observation](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/checkout.rs) needs a checkout path, a pinned revision and a Git reader. A branch check precedes the revision and clean-tree checks. The [summary](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/identity.rs) keeps the revision, base, owning tasks and run, and command judgment. It borrows only data. The host supplies the claim binding, and a summary cannot authorize a write.

For example, when a check repair moves a branch from `A` to `B`, delivery checks the repair reservation for `A`. A [repair](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/validate.rs) binds the checkout, branch, `B` and base. Local repairs, green-base refreshes and auto-fix conflict rewrites must verify the named branch, revision, clean checkout and base ancestry before publication or another review, even when the command list is empty. A completion conflict rewrite without auto-fix does not run that repair verification in `rebase_conflicting_pr_branch`. For a pull request whose head is not bound to a before-PR review, `refresh_conflicting_pr_branch` publishes it directly with a push pinned by `expected_local_sha` and the remote lease. When `reviewed_head_sha` is set, `PollDriver::dispatch_conflict` instead calls `rebase_conflicting_pr_branch` itself and returns `Delivery::RebasedForReview`: completion publishes nothing and returns `re_review_required`, so the pipeline re-reviews the rebased head and publishes it only after that review. [Base chase](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/freshness/rebase/chase.rs) keeps a recovered rewrite current when its certified base advances. The [push](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/publication.rs) checks its local revision again and retains the remote lease rules. For an adopted source repair, [publication verification](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/source_identity.rs) reconciles the existing PR against the run's recorded push. A failed observation supplies no permission to replace it. Delivery still owns the decision to open a PR and the completion loop.

## Allowed dependencies

This table is the complete allowlist of direct production dependencies between VCS subjects. Each row reads from consumer to supplier. A lower layer alone grants no access, and subjects in one layer are independent.

| Layer | Consumer | May directly use | What crosses the boundary |
| --- | --- | --- | --- |
| 1 | git | none | |
| 2 | operations | git | Revisions, remote names and fetches for the driver |
| 2 | worktree | git | Revision, checkout and integration operations |
| 2 | commit | git | Index and commit operations |
| 2 | validation | git | Revision and baseline facts |
| 3 | pr | operations | Operation names and answers for reads, publication and merge |
| 4 | checks | git, operations, pr, validation | Hosted results, changed paths, and whether a failure was the network |
| 5 | candidate | git, operations, pr, worktree, validation, commit, checks | Checkout, identity, publication, judgment and ref names |
| 6 | review | candidate, validation, pr | Immutable facts only |
| 7 | delivery | candidate, review, pr, worktree, commit, checks, operations | Pinned change, decision, merge or local integration, deadlines and refusal codes |

`delivery` may not use `git` or `validation`. When it needs a Git fact, such as whether one commit contains another, it asks `candidate` or `worktree`. [ORB-39854] removed those imports from `delivery` and `landing`, and the dependency guard keeps them out. [ORB-39855] removed the one in `completion_hold`, which now reads the changed paths through a `worktree::Checkout`. The placement task removed the rest from `failure`, `base` and `interrupted_review` before it moved them in.

```mermaid
flowchart TD
    delivery --> review
    delivery --> candidate
    delivery --> checks
    delivery --> commit
    delivery --> pr
    delivery --> worktree
    delivery --> operations
    review -.-> candidate
    review -.-> validation
    review -.-> pr
    candidate --> checks
    candidate --> commit
    candidate --> pr
    candidate --> worktree
    candidate --> validation
    candidate --> operations
    candidate --> git
    checks --> pr
    checks --> validation
    checks --> operations
    checks --> git
    commit --> git
    pr --> operations
    operations --> git
    worktree --> git
    validation --> git
```

Dashed edges carry immutable values only. Core supplies the concrete adapters from outside these subjects.

### Breaking the two cycles

Two groups of modules imported each other. The placement task broke both. Each step below names the import that closed a loop.

**`operations`, `git`, `remote_probe` and `completion_deadline`** (done)

1. `git/port.rs` calls `operations` to push a branch. Move `HostWriter` and `publish_with` into `operations`, and keep both names in the crate's public `git` module. `git` keeps the `Writer` trait.
2. `operations` imports `remote_probe` only for `fixed_wait`. Import it from `context::retry_wait`, where it is defined. Do the same in `delivery` and `landing`, which may not import `git`.
3. `completion_deadline` and `operations` use each other. Move the deadline into `operations`.
4. `git/integration.rs` takes `orbit_committer_identity` from `commit`. The function needs nothing from `commit`, so move it into `git`.

**`candidate`, `commit`, `resume`, `absorbed`, `conventions` and `handoff`** (done)

1. `commit` and `handoff` read implementer results through `candidate::claim`: `implementer_summary` and `carries_implementer_output`. Move these two readers into `commit`, with `handoff`. `carries_no_diff_artifacts` and `import_implementation_evidence` stay in `candidate::claim`. Only the commit action used them from `commit`, and step 4 moves it into `candidate`.
2. `conventions` imports `BranchFreshness` to print a list. Move `render_freshness_list` into `candidate`, and have the caller pass the finished text.
3. `commit/checkpoint.rs` uses `resume::retry_chain_to`, and `candidate` uses `resume::ensure_retry_descends_from`. Both only walk retry lineage. Move them into `commit` with `retry_lineage`.
4. The commit action asks `resume::commit_head_matches_failure_handoff`, whose answer needs `candidate`. Move the action's entry point, `commit/actions.rs`, into `candidate` as `commit_action`. It is also the only file in `commit` that uses `worktree`. The rest of `commit` stays below.
5. Move what is left of `resume` into `candidate` as `failure_handoff`, because `candidate::resume` already names another subject. Move all of `absorbed` there too.

For example, delivery can request a candidate validation and read the candidate's summary. It cannot import validation or receive a validation service through an alias. Validation accepts a path and revision so it never needs a worktree handle. A PR check that needs a base update reports the observation. Delivery asks the candidate to refresh and then requests a fresh observation.

Apply the same rule within a domain. For validation, the parent coordinates command, baseline and evidence. Baseline may use command, and command may use evidence. Evidence never calls command or baseline. A sibling may use an explicitly exposed interface in the permitted direction. Rust's `pub(super)` covers the entire parent subtree, so visibility alone cannot enforce the graph.

Core composition supplies the public ports. Existing crate, runtime and host boundaries continue to apply.

## Public interfaces

Here public means available to the intended caller. Start private, use `pub(super)` for parent and sibling access, and `pub(crate)` for deliberate internal paths spanning multiple levels. Reserve `pub` for supported external APIs under STD-02 §R8. A parent can selectively expose a type from a private implementation file. It preserves the namespace of a child that owns a separate subject.

The root exposes `git`, `pr`, `review_gate` and `validation` to Core today. Keep them, and keep any other public path that Core uses. Removing one needs a separate compatibility decision.

The [action dispatcher](../../../crates/orbit-engine/src/executor/automation/mod.rs) stays as it is: one match from a parsed action to one entry function. Action names and serialized values do not change.

## Construction and injection

Core composition [binds the target run](../run-execution/2_design.md#binding-the-target-run) to the engine's public port traits. Core can name the traits and their request and result values. The engine owns the action handlers and all private collaborators. Construction decides no business outcome.

Bind the [caller-owned ports](../run-execution/2_design.md#host-adapter-layout-and-interfaces) separately. A domain edge permits the operations needed by that caller. It never grants every operation in a namespace.

| Consumer | Constructor inputs or immutable facts |
| --- | --- |
| Git observation | `git::Reader` |
| Git mutation | `git::IndexWriter` for staging and commits, `git::Rewriter` for branch rewrites, or `git::Writer` for publication, plus a reader when needed |
| PR observation, publication and merge | `pr::Reader`, `pr::Publisher` and `pr::Merger` respectively, bound to separate collaborators |
| Validation | Git observations, `validation::CommandPort` and `validation::EvidencePort` |
| Candidate | Pinned identity, revision reader, checkout, validation and publication collaborators |
| Review | Immutable identity, validation judgment, hosted status and requirements |
| Delivery | Candidate, gate and PR observations. Supply the authorized landing operation only on the owner path. |

Candidate coordinates checkout, validation and publication. Delivery passes a candidate-owned summary and hosted observations to review. Review reads the judgment from that summary through its own allowed validation edge. Delivery never names the validation type. Review returns a decision or identifies missing evidence. It has no callback, clock, client or repository. A changed candidate invalidates the previous decision.

Keep the graph on the stack for the operation. Use owned handles for independently scheduled work. A shared immutable capability can use a borrowed trait object or a generic bound. Use shared ownership only where lifetimes and concurrency require it. No global registry or self-referential container is needed.

### Assembling a resumed completion

[ORB-39855] builds this. Today the completion driver takes the whole host. It should receive two borrowed readers and nothing wider while it observes. The entry function for `PrComplete` takes them from the host and passes them on. Polling already lives in `delivery/complete/`, moved there in [ORB-39849].

The sketch below shows the shape, not final names.

```rust
// Observation path
pub struct CompletionPorts<'a> {
    pub git: &'a dyn git::Reader,
    pub forge: &'a dyn pr::Reader,
}

pub(crate) struct CompletionAction<'a> {
    git: &'a dyn git::Reader,
    forge: &'a dyn pr::Reader,
}
```

The action builds its collaborators from those readers, the pinned identity, the requirements and the retained evidence:

```rust
let repository = git::ReadView::new(self.git);
let pull_requests = pr::ReadView::new(self.forge);
let observed = candidate::Observation::new(
    request.identity(), &repository, request.retained_evidence(),
);
let gate = review::Gate::new(request.requirements());
let completion = delivery::completion::Completion::new(
    &observed, &pull_requests, &gate,
);
completion.complete(request.query())
```

Each read view exposes observation methods only. Inside `Completion.poll`, the candidate checks the local revision and supplies its summary. The PR view calls `pr::Reader.observe` on run B's adapter and interprets the returned facts. The gate evaluates the summary and hosted status for `ddd3`. A failed lookup propagates an error. A different head invalidates the pinned view. Neither permits a write. Delivery owns the decision to wait, refuse or proceed. The action returns an owned outcome before the local values drop. No reader or host escapes in the result.

### Binding additional effects

Keep the remaining operations separate from the poll. Each effect binds its own port when the workflow selects it. An unavailable binding yields a typed refusal. Never open a default client to fill a missing port. Hosts that predate the ports can still choose the private operation route explicitly.

| Operation | Wiring inside VCS | Lifetime and checks |
| --- | --- | --- |
| Validate | `git::Reader` → revision facts, `validation::CommandPort` → command, `validation::EvidencePort` → retention. Validation owns both collaborators. | Run only when validation is requested. Return a judgment and evidence references for the pinned revision. |
| Publish a repair | A scoped `git::Writer` supplies the push. `pr::Publisher` supplies the PR publication operation. Candidate coordinates checkout, validation and publication. | Require repair authority. A changed head requires fresh observations and review. |
| Land locally | `git::Integrator` → `git::Integration` → worktree integration. | Bind before recording intent. Check owner and live run at each write. |
| Land through the forge | `pr::Merger` → `pr::merge::Merge` → owner landing. | Require owner authority, the reviewed head and a current decision. Recheck the binding and use the audited path at dispatch. |

The candidate used for publication has more collaborators than the immutable observation above. Create it only for that workflow.

```rust
// Representative interface notation. The candidate owns a pinned identity.
pub(crate) struct Candidate<'a> {
    identity: Identity,
    revisions: &'a dyn git::Reader,
    checkout: &'a worktree::Checkout<'a>,
    validation: &'a Validation<'a>,
    publication: &'a pr::publication::Publisher<'a>,
}

impl Candidate<'_> {
    pub(crate) fn validate(&self, request: &ValidationRequest)
        -> Result<ValidationSummary, OrbitError> { /* ... */ }
}
```

Keep long-lived collaborators in the constructor. Pass per-call scope, head, deadlines and requests to methods. Rebuild a pinned view after a head change. Keep claim authority in the runtime binding, never in caller-supplied JSON.

Under STD-02 §R42, Git owns its read and write ports and PR owns its forge ports. A checkout cannot integrate a branch, and a publication collaborator cannot merge a PR. Only owner landing receives local integration or audited merge capability. The host adapters implement these ports through the [existing audited path](../run-execution/2_design.md#what-each-consumer-receives). Keep project storage concrete while there is one backend. Give retention a narrow handle to the existing artifact capability. Keep domain logic concrete and substitute external adapters in tests.

## Two execution paths

### Command evidence

[Candidate validation](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/validate.rs) and [claim validation](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/claim/validation.rs) now construct [`Validation`](../../../crates/orbit-engine/src/executor/automation/vcs/validation/mod.rs) with a path, revision, bound command and independent evidence port ([ORB-39851]). The [command](../../../crates/orbit-engine/src/executor/automation/vcs/validation/command/mod.rs) calls [capture](../../../crates/orbit-engine/src/executor/automation/vcs/validation/evidence/capture.rs) before its temporary directory expires. [Baseline](../../../crates/orbit-engine/src/executor/automation/vcs/validation/baseline/mod.rs) uses the same runner and obtains detached checkouts through [Git](../../../crates/orbit-engine/src/executor/automation/vcs/git/checkout.rs).

1. Both callers request validation through the validation interface. The bound destination distinguishes claim and task evidence without a boolean mode parameter.
2. Command execution calls `CommandEvidence::capture`. It checks the invocation, confined paths, limits and digests, redacts complete text and withholds partial payloads. Preserve the distinction between absent, refused and captured evidence.
3. Validation gives the log to [retention](../../../crates/orbit-engine/src/executor/automation/vcs/validation/evidence/retention.rs). It verifies cached bytes and attaches chunks before each task manifest. An uncertain write remains incomplete and is never blindly retried. No private payload reaches the published log.
4. Return the judgment and log references. Diagnostic completeness cannot turn a command failure into a pass or decide baseline equivalence. The caller owns any recovery or handoff.

### Merge and completion

[GitMerge](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/merge.rs) selects a local fast-forward or a PR merge. Delivery owns that routing decision. The [PR domain](../../../crates/orbit-engine/src/executor/automation/vcs/pr/merge.rs) checks batch evidence and selects a permitted strategy. The [Core forge adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs) rechecks the executing run and owner role before submitting a merge through the audit path. Workers and replicas cannot obtain the merger.

1. Candidate supplies the pinned identity. Review evaluates the requirements for that identity. A worker may publish and hand off. Only an authorized owner may land.
2. Delivery checks the applicable hold and selects the route. Local integration uses the worktree. On the PR route, the provider supplies repository settings and branch rules. The PR domain validates the response and selects a permitted strategy. Keep flags private to `Capabilities`. A missing required flag remains an error.
3. Delivery passes the expected head and existing audit attribution through the authorized operation. A changed head invalidates prior evidence. An ambiguous result permits only the existing observation and reconciliation path. It cannot authorize another mutation.
4. Completion reconciles the actual landing before settlement. Quota exhaustion, a pending check and a rejected review remain distinct outcomes.

### Landing routes

Every Orbit merge is audited, needs an owner and names the reviewed head. Four callers can land a change:

| Caller | Route | In this migration |
| --- | --- | --- |
| [`git_merge`](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/merge.rs) | Local fast-forward or PR merge | Yes |
| [`pr_complete`](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/complete/mutation.rs) | PR merge | Yes |
| [`handoff_land`](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/landing/run.rs) | Local fast-forward or PR merge | Yes |
| [Core external merge](../../../crates/orbit-core/src/app/task/external_merge/land.rs) | PR merge for the owner sweep, operator `land` and merges that were waiting | No |

The first three use the engine's `pr::Merger` or `git::Integration`. The fourth sends through Core's own forge client, with its own checks and the same audit record. It stays as it is. A claim about "all landing routes" must cover it, and a change to landing policy must be made in both places.

## Proposed Rust rules

These are proposed additions to the Rust visibility and dependencies section of [STD-02](../../standards/STD-02-architecture-and-errors/rust/rules.md). The labels are local to this design. Existing §R2, §R6, §R8, §R39 and §R42 continue to apply. Approval of this design does not adopt them as standards. [ORB-39856] enforces VCS-4 for the ten subjects.

| Rule | Obligation on new or changed domain code | Evidence for rejection |
| --- | --- | --- |
| VCS-1 Ownership | A public or restricted domain operation MUST be a method or associated function on a type that owns state, invariants, a capability or a lifecycle. Free helpers MUST stay private except in focused utility leaves. | Flag an exported free operation. Review rejects a stateless wrapper that only groups unrelated functions. A leaf with delivery policy or artifact writes fails the utility exception. |
| VCS-2 Hierarchy | Each parent MUST explicitly expose its immediate child interfaces. Callers MUST enter siblings through those interfaces. A deeper path requires deliberate exposure at every intervening parent. | Reject a claim caller reaching through validation into a private retention file, including through an alias. Prefer private modules and parent visibility over distant ancestor qualifiers. |
| VCS-3 Namespaces | Parents MUST preserve subdomain names. They MAY expose owned types from private leaves. They MUST NOT forward a descendant's inventory of functions, constants and types through successive roots. | Accept `worktree::gc::Options`. Reject a new `vcs::WorktreeGcOptions` forwarding chain. Review each domain summary and exports together. |
| VCS-4 Direct edges | Domains MUST declare allowed direct dependencies and keep their graph acyclic, recursively. Transitive reachability grants no additional edge. | Reject `delivery → validation` even though candidate uses validation. Reject any reverse edge or sibling cycle. Inspect signature types, qualified calls, imports, aliases and re-exports. |
| VCS-5 Injection | Composition MUST supply narrow dependencies at construction. Methods MUST take operation inputs separately. One-call capabilities MAY be passed directly. A domain MUST NOT resolve a universal host or use a callback to invoke a forbidden domain. | Review constructor fields and callback targets against the allowlist. Reject a forge adapter that calls delivery or creates its own unaudited client. |

Use the §R6 enforcement order. Begin with crate edges and visibility, then Clippy restrictions and the [existing dependency gate](../../../scripts/architecture/check-dependency-direction.sh) for remaining module rules. Keep callback behavior and decisions duplicated behind permitted interfaces in review. [ORB-39856] extends the existing `check_vcs_siblings` rows, and adds one that keeps a host recovery callback from starting a run. Each row needs a case that passes and a forbidden import that fails, including through an alias and a crate-root export.

## Acceptance and compatibility

Before moving code, list the [crate-root exports](../../../crates/orbit-engine/src/lib.rs) and their consumers. Keep every path that another crate uses.

[ORB-39854] needs an independent review of the exact commit and a full Linux test run. For all three engine merge senders and for local landing, show that:

- a worker, an unbound, cancelled or finished run, a stale head, a refused review and a missing merge flag each send nothing;
- a run cancelled between the grant and the send also sends nothing;
- a lost reply leads to one send and then a read;
- the provider calls and audit rows match the previous behavior.

GitHub refuses to merge a merged PR and checks the head it is given. The larger risk is landing the wrong head, or settling a task without proof.

Review every task against these cases as well:

- Run the same deterministic requests through the public dispatcher. Compare outcomes, error classes, provider calls, mutation counts, audit attribution and persisted evidence with the existing behavior.
- Exercise claim and owner validation, including missing evidence, withheld partial output and an uncertain attachment. Confirm ownership checks and archive behavior remain intact.
- Exercise local holds, PR review refusal, stale heads, missing merge flags, ambiguous merges and successful settlement. Confirm a worker cannot land and a repeated observation cannot duplicate a mutation.
- Verify every dependency row and its forbidden cases. Confirm that existing consumers compile and that action names and stored formats do not change.
- Observe completion with only a fake Git reader and a fake forge reader. Verify the requested revision, a typed read failure and a changed head. Passing a publisher where a merger is needed must fail to compile.

## Concerns and honest limitations

- The table was checked against the code at `ff30cf1259` by applying the planned moves to a text scan of the production imports. Three forbidden edges remained: `delivery` to `git`, `git/port.rs` to `operations`, and `conventions` to `candidate`. The steps above remove each one. Treat the scan as close, not exact. The compiler and the guard decide.
- The older test fixtures bind no run. Tightening a binding in [ORB-39848] broke 83 of 4,754 tests until the fixtures named the executing run. Expect the same in [ORB-39854].
- A run's own reads still go through the whole host until its action has been narrowed. Only the consumers in the [run execution table](../run-execution/2_design.md#what-each-consumer-receives) are.
- Two landing implementations remain, one in the engine and one in Core.

## Task References

- [ORB-39838] — tracks the migration and records the approved scope.
- [ORB-39847] — isolated standalone VCS operation identifiers, attribution and dispatch adapter.
- [ORB-39848] — split Git reads, branch publication, index writes and rebase rewrites through core.
- [ORB-39849] — separated forge transport, publication and audited merge, moving polling and repair into `delivery`.
- [ORB-39850] — isolated worktree integration and checkout ownership.
- [ORB-39851] — separated validation commands, comparison and evidence.
- [ORB-39852] — grouped validation, claim handoff and repair around the candidate revision.
- [ORB-39853] — separated review decisions from observations and effects.
- [ORB-39854] — moves landing under delivery and removes direct Git calls.
- [ORB-39855] — gives completion its two readers and moves the completion hold.
- [ORB-39856] — guards the dependency table.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
