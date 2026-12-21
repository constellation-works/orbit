---
title: "VCS domains — Design"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-20
status: Draft
feature: vcs-domain
doc_role: design
summary: "Define Rust module boundaries, direct dependencies, public interfaces and composition for automation VCS."
tags: [vcs-domain]
---

# VCS domains — Design

Use the domain name to locate behavior, the owning type to discover operations and its constructor to see dependencies. A parent decides which parts of its children callers may use.

- [Directory map](#directory-map)
- [Allowed dependencies](#allowed-dependencies)
- [Public interfaces](#public-interfaces)
- [Construction and injection](#construction-and-injection)
  - [Assembling a resumed completion](#assembling-a-resumed-completion)
- [Two execution paths](#two-execution-paths)
- [Proposed Rust rules](#proposed-rust-rules)
- [Acceptance and compatibility](#acceptance-and-compatibility)

For reusable examples, see [module hierarchy](../../design-patterns/module_hierarchy.md), [dependency injection](../../design-patterns/dependency_injection.md) and [composition root](../../design-patterns/composition_root.md).

## Directory map

The [current root](../../../crates/orbit-engine/src/executor/automation/vcs/mod.rs) collects exports from several depths. A reader must follow them to tell whether a name represents an operation, a policy or a provider response. The proposed root exposes eight subjects and the entry points to their private assembly. Each directory below has its own `mod.rs`. Braces group separate private files. Tests and platform variants are omitted.

```text
automation/
├── mod.rs                         exposes subject namespaces
├── dispatcher/                    deterministic action dispatch
└── vcs/
    ├── mod.rs
    ├── assembly.rs                    private action construction
    ├── operations/                shared values only
    │   └── {identifier,attribution}.rs
    ├── git/
    │   └── {repository,branch,commit,diff,remote,rebase,conventions}.rs
    ├── pr/
    │   ├── {pull_request,identity,status,body,attribution,screenshots}.rs
    │   ├── publication/{creation,reuse,promotion}.rs
    │   ├── checks/{checks,required,classification,failure,rerun,recovery}.rs
    │   └── merge/{merge,capabilities,strategy,outcome,evidence}.rs
    ├── worktree/
    │   ├── {worktree,identity,registration,integration,dependency,recovery}.rs
    │   └── gc/{collector,classification,reclamation,report}.rs
    ├── validation/
    │   ├── {validation,scope,criteria,judgment}.rs
    │   ├── command/{command,execution,output}.rs
    │   ├── evidence/{evidence,manifest,retention,log}.rs
    │   └── baseline/{baseline,comparison,failure,hold}.rs
    ├── candidate/
    │   ├── {candidate,identity,checkout,publication,freshness,resume,recovery}.rs
    │   └── claim/{claim,observation,carry,validation,handoff}.rs
    ├── review/
    │   └── {gate,decision,requirements,repair,interruption,deferral,light_delivery}.rs
    └── delivery/
        ├── {delivery,handoff,attribution,failure,recovery}.rs
        ├── landing/{landing,observation,local,pull_request,watch,receipt}.rs
        └── completion/{completion,deadline,hold,polling,refresh,conflict,reconciliation}.rs
```

This tree shows the proposed [engine layout](../run-execution/2_design.md#engine-layout-and-interfaces) (aligned with the run execution proposal in [ORB-39570]). The current source lives under `executor/automation/vcs`. The [Core forge transport](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/transport.rs) selects a quota class for each operation, sends GitHub requests and decodes JSON (separated in [ORB-39849]). The [PR domain](../../../crates/orbit-engine/src/executor/automation/vcs/pr/mod.rs) interprets those values, checks identity and selects a permitted merge strategy. [Delivery](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/mod.rs) owns polling, gates, repair and settlement.

[VCS review](../../../crates/orbit-engine/src/executor/automation/vcs/review/mod.rs) evaluates immutable observations ([ORB-39853]). The public [review gate](../../../crates/orbit-engine/src/executor/automation/vcs/review_gate.rs) still performs Git operations for Core. The separate [automation action](../../../crates/orbit-engine/src/executor/automation/review/mod.rs) normalizes verdict spellings. Core decides who can review and records the verdict.

For example, a reviewer settles head `H` on base `B`. Before opening the PR, delivery reads the checkout and passes both commits to the gate. A different head or a changed pinned base requires a fresh review. Only validation records for this run and both commits can describe the change. During completion a missing reported head cannot satisfy the pin. An owed check that has yet to succeed explicitly can keep delivery waiting even on a mergeable PR. Delivery still checks publication identity, applies its deadline and enforces the merge condition at dispatch.

The [mapped skip decision](../../../crates/orbit-engine/src/executor/automation/vcs/review/light_delivery.rs) can request a guard for one base, head, tag and path. Its caller runs the guard and returns the outcome to that request. The same separation applies to sandbox probes and interrupted repairs. Candidate recovery locates the preserved commit and rechecks deferred commands against the current gates.

The [identifier](../../../crates/orbit-engine/src/executor/automation/vcs/operations/identifier.rs) and [attribution](../../../crates/orbit-engine/src/executor/automation/vcs/operations/attribution.rs) values now stand alone ([ORB-39847]). The private [dispatch adapter](../../../crates/orbit-engine/src/executor/automation/vcs/operations/dispatch.rs) parses the wire label once per dispatch and routes a recognized operation inside the existing quota scope. A final-pass read can spend the delivery reserve while remaining a read.

During migration the [parent module](../../../crates/orbit-engine/src/executor/automation/vcs/operations/mod.rs) keeps the old imports available. The Core forge adapter and private dispatch share the [PR wire protocol](../../../crates/orbit-engine/src/executor/automation/vcs/operations/pr/mod.rs). Git, PR and CI callers still use the wire labels. Candidate and evidence publication also use the ref namespace, validation and retry limits. Completion and landing still consume CI answers, refusal codes, deadlines, quota holds and transient failure classification. Move each of those with the port that owns it. The target shared contract retains only the two value modules.

The [core Git adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) now resolves commit IDs and reads raw status through `git::Reader` ([ORB-39848]). Its branch writer checks the bound run before publication and immediately before each attempt. For example, if a run is cancelled while the engine checks a refused push, the next attempt stops before spawning Git. The [retry policy](../../../crates/orbit-engine/src/executor/automation/vcs/operations/push_retry.rs) still owns lease checks and confirmation. Both the adapter and the remaining engine callers use the same [supervised Git commands](../../../crates/orbit-exec/src/git/mod.rs). Candidate and evidence refs still use the private operation route.

For a local commit the [index](../../../crates/orbit-engine/src/executor/automation/vcs/commit/git_ops.rs) borrows a `git::IndexWriter` ([ORB-39848]). It supplies exact additions, removals and commit metadata. A [rebase](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/freshness/rebase.rs) borrows a separate `git::Rewriter` for the rewrite and any authorized reset or abort. The host checks the executing target at admission and at each write. The original batch can still supply the task list on a resumed run. Standalone recovery outside the commit action and reviewer repairs retain their existing drivers.

[Admission](../../../crates/orbit-engine/src/executor/automation/vcs/admission/mod.rs) verifies [dependency delivery](../../../crates/orbit-engine/src/executor/automation/vcs/admission/dependency_delivery.rs) against the exact commit [setup](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/setup.rs) will check out. [`worktree::Checkout`](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/checkout.rs) wraps a `git::ReadView` for one path. [Branch publication](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/publication.rs) uses it to read the branch again after reconciling a moved remote. The [cleanup adapter](../../../crates/orbit-engine/src/executor/automation/vcs/cleanup.rs) supplies host target ownership to [`worktree::gc::Collector`](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/gc/collector.rs), which retains the collection checks.

[Local delivery](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/local.rs) decides whether the batch may land and records attribution. [Worktree](../../../crates/orbit-engine/src/executor/automation/vcs/worktree/merge.rs) prepares the checkout and integrates the candidate through [`git::Integration`](../../../crates/orbit-engine/src/executor/automation/vcs/git/integration.rs). [Handoff landing](../../../crates/orbit-engine/src/executor/automation/vcs/landing/local.rs) records its own intent before a fast-forward. All hosts, including fixtures, must grant integration explicitly before that intent. When a batch requires PR review, `Batch::verify_contained` checks whether the synchronized base already contains it. Only `Batch::integrate` accepts the callback that records landing intent. If a rebase or remote merge fails and Git or the host refuses the abort, report both failures and identify the checkout to inspect. Preserve the original timeout when applicable. The [dependency guard](../../../scripts/architecture/check-dependency-direction.sh) restricts worktree to Git among VCS siblings.

The [candidate workflow](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/mod.rs) now owns claim observation and handoff, resume, freshness, validation, branch publication and proof of source repair ([ORB-39852]). [Observation](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/checkout.rs) needs a checkout path, a pinned revision and a Git reader. A branch check precedes the revision and clean-tree checks. The [summary](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/identity.rs) keeps the revision, base, owning tasks and run, and command judgment. It borrows only data. The host supplies the claim binding, and a summary cannot authorize a write.

For example, when a check repair moves a branch from `A` to `B`, delivery checks the repair reservation for `A`. A [repair](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/validate.rs) binds the checkout, branch, `B` and base. Local repairs, green-base refreshes and auto-fix conflict rewrites must verify the named branch, revision, clean checkout and base ancestry before publication or another review, even when the command list is empty. A completion conflict rewrite without auto-fix does not run that repair verification in `rebase_conflicting_pr_branch`; `refresh_conflicting_pr_branch` publishes it directly with a push pinned by `expected_local_sha` and the remote lease. [Base chase](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/freshness/rebase/chase.rs) keeps a recovered rewrite current when its certified base advances. The [push](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/publication.rs) checks its local revision again and retains the remote lease rules. For an adopted source repair, [publication verification](../../../crates/orbit-engine/src/executor/automation/vcs/candidate/source_identity.rs) reconciles the existing PR against the run's recorded push. A failed observation supplies no permission to replace it. Delivery still owns the decision to open a PR and the completion loop.

## Allowed dependencies

This table is the complete allowlist of direct production dependencies **within VCS**. Each row reads from consumer to supplier. The six layers give a construction order. A lower rank alone grants no access. Same-rank domains are independent.

| Layer | Consumer | May directly use | What crosses the boundary |
| --- | --- | --- | --- |
| 1 | operations | none | Shared identifiers and attribution only |
| 2 | git | operations | Operation values for Git reads and writes |
| 2 | pr | operations | Operation values for forge reads, publication and merge |
| 3 | worktree | git | Revision, checkout and integration operations |
| 3 | validation | git | Revision and baseline facts |
| 4 | candidate | git, pr, worktree, validation | Checkout, identity, publication and judgment |
| 5 | review | candidate, validation, pr | Candidate facts, local evidence and hosted status |
| 6 | delivery | candidate, review, pr, worktree | Pinned change, decision, remote merge or local integration |

Each arrow points to a direct dependency. Dashed edges grant only immutable values. Solid edges grant the listed operations. This draft redirects the two former `provider` edges to `operations`. The other 13 destinations stay the same. Composition supplies concrete adapters outside the eight subjects.

```mermaid
flowchart TD
    delivery --> review
    delivery --> candidate
    delivery --> pr
    delivery --> worktree
    review -.-> candidate
    review -.-> validation
    review -.-> pr
    candidate --> git
    candidate --> pr
    candidate --> worktree
    candidate --> validation
    worktree --> git
    validation --> git
    git -.-> operations
    pr -.-> operations
```

For example, delivery can request a candidate validation and read the candidate's summary. It cannot import validation or receive a validation service through an alias. Validation accepts a path and revision so it never needs a worktree handle. A PR check that needs a base update reports the observation. Delivery asks the candidate to refresh and then requests a fresh observation.

Apply the same rule within a domain. For validation, the parent coordinates command, baseline and evidence. Baseline may use command, and command may use evidence. Evidence never calls command or baseline. A sibling may use an explicitly exposed interface in the permitted direction. Rust's `pub(super)` covers the entire parent subtree, so visibility alone cannot enforce the graph.

Core composition supplies the public ports. The engine's private assembler may name every VCS subject to construct the graph. The action dispatcher may invoke its entry points. Neither is a ninth domain. Existing crate, runtime and host boundaries continue to apply.

## Public interfaces

Here public means available to the intended caller. Start private, use `pub(super)` for parent and sibling access, and `pub(crate)` for deliberate internal paths spanning multiple levels. Reserve `pub` for supported external APIs under STD-02 §R8. A parent can selectively expose a type from a private implementation file. It preserves the namespace of a child that owns a separate subject.

```rust
// vcs/mod.rs, selected namespaces exposed to core for port binding
mod assembly;
pub use assembly::CompletionPorts;
pub(crate) use assembly::CompletionAction;

pub(crate) mod candidate;
pub(crate) mod delivery;
pub mod git;
pub mod pr;
pub mod operations;
pub(crate) mod review;
pub mod validation;
pub(crate) mod worktree;
```

```rust
// vcs/validation/mod.rs
pub(crate) mod baseline;
pub(crate) mod command;
pub(crate) mod evidence;

mod criteria;
mod judgment;
mod scope;
mod validation;

pub(crate) use criteria::Criteria;
pub(crate) use judgment::Judgment;
pub(crate) use scope::Scope;
pub(crate) use validation::Validation;
pub use command::CommandPort;
pub use evidence::EvidencePort;
```

The proposed interface below names the principal types and methods. A dot denotes a receiver, `::` an associated function or namespace. Requests, lifetimes and error types are abbreviated. Each row describes an interface to its permitted consumers, without requiring every listed method to be visible across the crate.

| Namespace | Operations | Returned values and supporting types |
| --- | --- | --- |
| `operations` | `Identifier::parse`, `Attribution::new` | Shared values only. Each port owns its feature-specific request and result. |
| `git` | `ReadView.revision`, `.diff`, `Repository.commit`, `.branch`, `.remote`, `Branch.rebase`, `Remote.fetch`, `.push` | Commit, Diff, Branch, Remote, BaseSyncMode |
| `pr` | `ReadView.status`, `.find`, `PullRequests.open`, `PullRequest.prepare`, `.promote`, `.close` | PullRequest, Identity, Body, Status |
| `pr::checks` | `Checks.observe`, `.required`, `RequiredChecks.verify`, `Failure.classify`, `Rerun.execute` | Check, State, RequiredChecks, Failure, rerun outcome |
| `pr::merge` | `Capabilities.preferred_strategy`, `.allows_auto_merge`, `Merge.execute`, `Evidence.verify` | Capabilities, Strategy, Outcome, Evidence |
| `worktree` | `Worktree::setup`, `Worktree::open`, `.integrate`, `.recover`, `Dependency.scan` | Worktree, Identity, Recovery, dependency evidence |
| `worktree::gc` | `Collector.inspect`, `.collect`, `Report.reclaimed`, `.retained`, `.failures` | Options, Report, Reclamation, Recovery |
| `validation` | `Validation.execute`, `Criteria.unmet`, `Judgment.passed` | Scope, Criteria, Judgment |
| `validation::command` | `Command.execute`, `Execution.output`, `.evidence` | Execution, Output |
| `validation::evidence` | `CommandEvidence::capture`, `Manifest.verify`, `Retention.retain`, `ValidationLog.attach` | CaptureOutcome, Manifest, ValidationLog |
| `validation::baseline` | `Baseline.compare`, `Comparison.inherited`, `Hold.evaluate` | Comparison, KnownFailure, Hold |
| `candidate` | `Observation::new`, `Candidate.validate`, `.publish`, `.resume`, `.refresh`, `.recover` | Observation, Identity, Checkout, Publication, validation summary |
| `candidate::claim` | `Claim::current`, `.carry`, `.validate`, `.handoff`, `Observation.verify` | Observation, Handoff |
| `review` | `Gate.evaluate`, `Requirements.verify`, `Repair.verify`, `Deferral.probe`, `LightDelivery.evaluate` | Decision, Requirements, repair and deferral results |
| `delivery` | `Delivery.merge`, `Handoff.accept`, `Failure.handoff`, `Recovery.resume` | Accepted handoff or refusal, recovery result |
| `delivery::landing` | `Landing.observe`, `.land`, `Watch.checks`, `Receipt.verify` | Observation, Receipt |
| `delivery::completion` | `Completion.poll`, `.complete`, `Hold.evaluate`, `Deadline.remaining`, `Reconciliation.reconcile` | Hold, deadline and settlement result |

### Dispatcher contract

Keep translation of existing JSON action payloads at [the dispatcher boundary](../../../crates/orbit-engine/src/executor/automation/mod.rs). The dispatch workflow routes typed requests. Resolve one owner per action. Keep provider wire decoding at the external boundary. Domain methods take typed inputs and return typed outcomes or errors.

| Existing action | Proposed receiver and method, in matching order |
| --- | --- |
| ClaimCandidateCarry, ClaimHandoff, ClaimValidate | `claim.carry`, `claim.handoff`, `claim.validate` |
| CandidateResume, CandidateValidate | `candidate.resume`, `candidate.validate` |
| GitCommit, GitRebase, GitPush | `repository.commit`, `branch.rebase`, `remote.push` |
| WorktreeSetup, WorktreeGc | `Worktree::setup`, `collector.collect` |
| PrOpen, PrPrepare, PrPromote | `pull_requests.open`, `pull_request.prepare`, `pull_request.promote` |
| GitMerge, PrFailureHandoff | `delivery.merge`, `failure.handoff` |
| HandoffLand, PrChecksWatch, PrComplete | `landing.land`, `watch.checks`, `completion.complete` |

## Construction and injection

Core composition [binds the target run](../run-execution/2_design.md#binding-the-target-run) to the engine's public port traits through `automation::vcs`. Core can name the traits, their request and result values and the constructor inputs. The engine owns the action handlers and all private collaborators. Construction decides no business outcome.

Bind the [caller-owned ports](../run-execution/2_design.md#activities-and-automation) separately. A domain edge permits the operations needed by that caller. It never grants every operation in a namespace.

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

Follow the [resumed observation of PR 85](../run-execution/2_design.md#from-a-checkpoint-to-a-pr-observation). In the proposed constructor graph, Core supplies two borrowed readers. The automation dispatcher calls `vcs::CompletionAction::new` at construction. This constructor consumes the input and stores the two typed references separately. The dispatcher retains the handler. The handler has no access to the concrete host.

```rust
// Proposed automation/vcs/assembly.rs, observation path
pub struct CompletionPorts<'a> {
    pub git: &'a dyn git::Reader,
    pub forge: &'a dyn pr::Reader,
}

pub(crate) struct CompletionAction<'a> {
    git: &'a dyn git::Reader,
    forge: &'a dyn pr::Reader,
}
```

At step 8 the dispatcher decodes `PrComplete` and calls `CompletionAction.complete` with the pinned identity, requirements and retained evidence. The handler builds the collaborators and calls the [dispatcher's designated receiver](#dispatcher-contract), `delivery::completion::Completion.complete`. The sketch shows only the dependencies for observing the current head.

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

Each read view exposes observation methods only. Inside `Completion.poll`, the candidate checks the local revision and supplies its summary. The PR view calls `pr::Reader.observe` on run B's adapter and interprets the returned facts. The gate evaluates the summary and hosted status for `ddd3`. A failed lookup propagates an error. A different head invalidates the pinned view. Neither permits a write. Delivery owns the decision to wait, refuse or proceed. The assembler returns the owned outcome before the local values drop.

### Binding additional effects

Keep the remaining operations separate from the poll. Core supplies only the capabilities admitted for the invocation, each to its own handler. The VCS assembler builds the following collaborators when the workflow selects the corresponding operation. An unavailable binding yields a typed refusal. Never open a default client to fill a missing port.

| Operation | Wiring inside VCS | Lifetime and checks |
| --- | --- | --- |
| Validate | `git::Reader` → revision facts, `validation::CommandPort` → command, `validation::EvidencePort` → retention. Validation owns both collaborators. | Run only when validation is requested. Return a judgment and evidence references for the pinned revision. |
| Publish a repair | A scoped `git::Writer` supplies the push. `pr::Publisher` supplies the PR publication operation. Candidate coordinates checkout, validation and publication. | Require repair authority. A changed head requires fresh observations and review. |
| Land locally | `git::Integrator` → `git::Integration` → worktree integration. | Bind before recording intent. Check owner and live run at each write. |
| Land through the forge | `pr::Merger` → `pr::merge::Merge` → owner landing. | Require owner authority, the reviewed head and a current decision. Recheck the binding and use the audited path at dispatch. |

The candidate used for publication has more collaborators than the immutable observation above. The assembler creates it only for that workflow.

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

Under STD-02 §R42, Git owns its read and write ports and PR owns its forge ports. A checkout cannot integrate a branch, and a publication collaborator cannot merge a PR. Only owner landing receives local integration or audited merge capability. The host adapters implement these ports through the [existing audited path](../run-execution/2_design.md#what-each-consumer-receives). The operations contract imports neither consumer. Keep project storage concrete while there is one backend. Give retention a narrow handle to the existing artifact capability. Keep domain logic concrete and substitute external adapters in tests.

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

## Proposed Rust rules

These are proposed additions to the Rust visibility and dependencies section of [STD-02](../../standards/STD-02-architecture-and-errors/rust/rules.md). The labels are local to this design. Existing §R2, §R6, §R8, §R39 and §R42 continue to apply. The table describes how a future implementation would be reviewed and checked.

| Rule | Obligation on new or changed domain code | Evidence for rejection |
| --- | --- | --- |
| VCS-1 Ownership | A public or restricted domain operation MUST be a method or associated function on a type that owns state, invariants, a capability or a lifecycle. Free helpers MUST stay private except in focused utility leaves. | Flag an exported free operation. Review rejects a stateless wrapper that only groups unrelated functions. A leaf with delivery policy or artifact writes fails the utility exception. |
| VCS-2 Hierarchy | Each parent MUST explicitly expose its immediate child interfaces. Callers MUST enter siblings through those interfaces. A deeper path requires deliberate exposure at every intervening parent. | Reject a claim caller reaching through validation into a private retention file, including through an alias. Prefer private modules and parent visibility over distant ancestor qualifiers. |
| VCS-3 Namespaces | Parents MUST preserve subdomain names. They MAY expose owned types from private leaves. They MUST NOT forward a descendant's inventory of functions, constants and types through successive roots. | Accept `worktree::gc::Options`. Reject a new `vcs::WorktreeGcOptions` forwarding chain. Review each domain summary and exports together. |
| VCS-4 Direct edges | Domains MUST declare allowed direct dependencies and keep their graph acyclic, recursively. Transitive reachability grants no additional edge. | Reject `delivery → validation` even though candidate uses validation. Reject any reverse edge or sibling cycle. Inspect signature types, qualified calls, imports, aliases and re-exports. |
| VCS-5 Injection | Composition MUST supply narrow dependencies at construction. Methods MUST take operation inputs separately. One-call capabilities MAY be passed directly. A domain MUST NOT resolve a universal host or use a callback to invoke a forbidden domain. | Review constructor fields and callback targets against the allowlist. Reject a forge adapter that calls delivery or creates its own unaudited client. |

Use the §R6 enforcement order. Begin with crate edges and visibility, then Clippy restrictions and the [existing dependency gate](../../../scripts/architecture/check-dependency-direction.sh) for remaining module rules. Keep callback behavior and decisions duplicated behind permitted interfaces in review. The proposal adds no active gate.

## Acceptance and compatibility

Before moving code, inventory the [crate-root exports](../../../crates/orbit-engine/src/lib.rs) and external consumers. Separate supported external paths from internal shortcuts. Keep any required compatibility exports at the outer public boundary with a named consumer. Migrate internal callers to owner paths. Removing an externally supported path requires a separate compatibility decision.

Review a future implementation against these observable cases.

- Run the same deterministic requests through the public dispatcher. Compare outcomes, error classes, provider calls, mutation counts, audit attribution and persisted evidence with the existing behavior.
- Exercise claim and owner validation, including missing evidence, withheld partial output and an uncertain attachment. Confirm ownership checks and archive behavior remain intact.
- Exercise local holds, PR review refusal, stale heads, missing merge flags, ambiguous merges and successful settlement. Confirm a worker cannot land and a repeated observation cannot duplicate a mutation.
- Verify every dependency row and the negative cases above. Confirm existing consumers compile and that the action names and serialized formats remain stable.
- Assemble the observation path with fake Git and forge readers alone. Verify the requested revision, typed read failure and changed-head outcome. Supplying a publisher in place of a merger must fail to compile. Verify missing owner authority leaves the merge call count at zero.

The review question is whether these boundaries hold for both delivery routes and the claim path. Approval of the design and adoption of shared rules are separate decisions.

## Task References

- [ORB-39570] — aligned VCS contracts and host wiring with the run execution proposal.
- [ORB-39847] — isolated standalone VCS operation identifiers, attribution and dispatch adapter.
- [ORB-39848] — split Git reads, branch publication, index writes and rebase rewrites through core.
- [ORB-39849] — separated forge transport, publication and audited merge, moving polling and repair into `delivery`.
- [ORB-39850] — isolated worktree integration and checkout ownership.
- [ORB-39851] — separated validation commands, comparison and evidence.
- [ORB-39852] — grouped validation, claim handoff and repair around the candidate revision.
- [ORB-39853] — separated review decisions from observations and effects.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
