---
title: "VCS domains — Design"
type: design
owner: codex
created_date: 2026-12-19
updated_date: 2026-12-19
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
- [Two execution paths](#two-execution-paths)
- [Proposed Rust rules](#proposed-rust-rules)
- [Acceptance and compatibility](#acceptance-and-compatibility)

For reusable examples, see [module hierarchy](../../design-patterns/module_hierarchy.md), [dependency injection](../../design-patterns/dependency_injection.md) and [composition root](../../design-patterns/composition_root.md).

## Directory map

The [current root](../../../crates/orbit-engine/src/executor/automation/vcs/mod.rs) collects exports from several depths. A reader must follow them to tell whether a name represents an operation, a policy or a provider response. The proposed root contains a module summary and eight module declarations. Each directory below has its own `mod.rs`. Braces group separate private files. Tests and platform variants are omitted.

```text
executor/automation/
├── mod.rs                         deterministic action adapter
├── composition/
│   └── vcs.rs                     VCS wiring in the existing composition path
└── vcs/
    ├── mod.rs
    ├── provider/
    │   ├── {operation,dispatcher,quota,diagnostics}.rs
    │   ├── git/{client,response}.rs
    │   └── github/{client,pull_request,checks,workflow,response,parsing}.rs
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

The directories group responsibilities. Keep a cohesive implementation together until a split gives it a distinct owner. For example, move the current `required` command logic under validation, the provider decoding in `pr_answers` under the provider adapter and the check and merge decisions into `pr`. Split `review_gate` repository reads from review policy. Let the candidate expose facts about its revision to review. Move workflow polling out of `pr/complete` into delivery.

## Allowed dependencies

This table is the complete allowlist of direct production dependencies **within VCS**. Each row reads from consumer to supplier. The six layers give a construction order. A lower rank alone grants no access. Same-rank domains are independent.

| Layer | Consumer | May directly use | What crosses the boundary |
| --- | --- | --- | --- |
| 1 | provider | none | External operation contracts and transport |
| 2 | git | provider | Git operation identifiers and results |
| 2 | pr | provider | Forge operation identifiers and results |
| 3 | worktree | git | Revision, checkout and integration operations |
| 3 | validation | git | Revision and baseline facts |
| 4 | candidate | git, pr, worktree, validation | Checkout, identity, publication and judgment |
| 5 | review | candidate, validation, pr | Candidate facts, local evidence and hosted status |
| 6 | delivery | candidate, review, pr, worktree | Pinned change, decision, remote merge or local integration |

Each arrow points to a direct dependency. The table governs if the diagram drifts.

```mermaid
flowchart TD
    delivery --> review
    delivery --> candidate
    delivery --> pr
    delivery --> worktree
    review --> candidate
    review --> validation
    review --> pr
    candidate --> git
    candidate --> pr
    candidate --> worktree
    candidate --> validation
    worktree --> git
    validation --> git
    git --> provider
    pr --> provider
```

For example, delivery can request a candidate validation and read the candidate's summary. It cannot import validation or receive a validation service through an alias. Validation accepts a path and revision so it never needs a worktree handle. A PR check that needs a base update reports the observation. Delivery asks the candidate to refresh and then requests a fresh observation.

Apply the same rule within a domain. For validation, the parent coordinates command, baseline and evidence. Baseline may use command, and command may use evidence. Evidence never calls command or baseline. A sibling may use an explicitly exposed interface in the permitted direction. Rust's `pub(super)` covers the entire parent subtree, so visibility alone cannot enforce the graph.

The composition unit may name every domain to construct the graph. The action adapter may invoke its entry points. Neither is a ninth domain. Existing crate, runtime and host boundaries continue to apply.

## Public interfaces

Here public means available to the intended caller. Start private, use `pub(super)` for parent and sibling access, and `pub(crate)` for deliberate internal paths spanning multiple levels. Reserve `pub` for supported external APIs under STD-02 §R8. A parent can selectively expose a type from a private implementation file. It preserves the namespace of a child that owns a separate subject.

```rust
// vcs/mod.rs, internal view
pub(crate) mod candidate;
pub(crate) mod delivery;
pub(crate) mod git;
pub(crate) mod pr;
pub(crate) mod provider;
pub(crate) mod review;
pub(crate) mod validation;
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
```

The proposed interface below names the principal types and methods. A dot denotes a receiver, `::` an associated function or namespace. Requests, lifetimes and error types are abbreviated. Each row describes an interface to its permitted consumers, without requiring every listed method to be visible across the crate.

| Namespace | Operations | Returned values and supporting types |
| --- | --- | --- |
| `provider` | `Operation::parse`, `Operation.is_mutating`, `Dispatcher.execute`, `Quota.reset_at` | Operation result, quota and attribution. Clients stay private. |
| `git` | `Repository.revision`, `.diff`, `.commit`, `.branch`, `.remote`, `Branch.rebase`, `Remote.fetch`, `.push` | Commit, Diff, Branch, Remote, BaseSyncMode |
| `pr` | `PullRequests.open`, `.find`, `PullRequest.prepare`, `.promote`, `.status`, `.close` | PullRequest, Identity, Body, Status |
| `pr::checks` | `Checks.observe`, `.required`, `RequiredChecks.verify`, `Failure.classify`, `Rerun.execute` | Check, State, RequiredChecks, Failure, rerun outcome |
| `pr::merge` | `Capabilities.preferred_strategy`, `.allows_auto_merge`, `Merge.execute`, `Evidence.verify` | Capabilities, Strategy, Outcome, Evidence |
| `worktree` | `Worktree::setup`, `Worktree::open`, `.integrate`, `.recover`, `Dependency.scan` | Worktree, Identity, Recovery, dependency evidence |
| `worktree::gc` | `Collector.inspect`, `.collect`, `Report.reclaimed`, `.retained`, `.failures` | Options, Report, Reclamation, Recovery |
| `validation` | `Validation.execute`, `Criteria.unmet`, `Judgment.passed` | Scope, Criteria, Judgment |
| `validation::command` | `Command.execute`, `Execution.output`, `.evidence` | Execution, Output |
| `validation::evidence` | `CommandEvidence::capture`, `Manifest.verify`, `Retention.retain`, `ValidationLog.attach` | CaptureOutcome, Manifest, ValidationLog |
| `validation::baseline` | `Baseline.compare`, `Comparison.inherited`, `Hold.evaluate` | Comparison, KnownFailure, Hold |
| `candidate` | `Candidate.validate`, `.publish`, `.resume`, `.refresh`, `.recover` | Identity, Checkout, Publication, validation summary |
| `candidate::claim` | `Claim::current`, `.carry`, `.validate`, `.handoff`, `Observation.verify` | Observation, Handoff |
| `review` | `Gate.evaluate`, `Requirements.verify`, `Repair.verify`, `Deferral.probe`, `LightDelivery.evaluate` | Decision, Requirements, repair and deferral results |
| `delivery` | `Delivery.merge`, `Handoff.accept`, `Failure.handoff`, `Recovery.resume` | Accepted handoff or refusal, recovery result |
| `delivery::landing` | `Landing.observe`, `.land`, `Watch.checks`, `Receipt.verify` | Observation, Receipt |
| `delivery::completion` | `Completion.poll`, `.complete`, `Hold.evaluate`, `Deadline.remaining`, `Reconciliation.reconcile` | Hold, deadline and settlement result |

### Dispatcher contract

Keep [the dispatcher](../../../crates/orbit-engine/src/executor/automation/mod.rs) as the adapter between existing JSON action payloads and typed requests. Resolve one owner per action. Keep provider wire decoding at the external boundary. Domain methods take typed inputs and return typed outcomes or errors.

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

Build the dependencies needed for the current action in one execution scope. The composition code constructs objects and supplies them to the dispatcher. It makes no policy decisions. The example shows the full graph for review. A read-only status request needs only the forge path.

```rust
// Illustrative wiring. Adapters borrow the existing host and preserve its audit path.
let git_port = GitAdapter::new(host);
let forge_port = ForgeAdapter::new(host);
let runner = CommandAdapter::new(host);
let artifacts = ValidationArtifacts::new(host);

let repository = git::Repository::new(&git_port);
let pull_requests = pr::PullRequests::new(&forge_port);
let worktree = worktree::Worktree::open(&repository, checkout)?;
let validation = validation::Validation::new(&repository, &runner, &artifacts);
let candidate = candidate::Candidate::new(
    &repository, &worktree, &validation, &pull_requests, identity,
);
let gate = review::Gate::new(&candidate, &validation, &pull_requests);
let delivery = delivery::Delivery::new(&candidate, &gate, &pull_requests, &worktree);
```

Keep the graph on the stack for the operation. Use owned handles for independently scheduled work. A shared immutable capability can use a borrowed trait object or a generic bound. Use shared ownership only where lifetimes and concurrency require it. No global registry or self-referential container is needed.

```rust
// Representative interface notation. The candidate owns a pinned identity.
pub(crate) struct Candidate<'a> {
    identity: Identity,
    repository: &'a Repository<'a>,
    worktree: &'a Worktree<'a>,
    validation: &'a Validation<'a>,
    pull_requests: &'a PullRequests<'a>,
}

impl Candidate<'_> {
    pub(crate) fn validate(&self, request: &ValidationRequest)
        -> Result<ValidationSummary, OrbitError> { /* ... */ }
}
```

Keep long-lived collaborators in the constructor. Pass per-call scope, head, deadlines and requests to methods. Rebuild a pinned view after a head change. Keep claim authority in the runtime binding, never in caller-supplied JSON.

Under STD-02 §R42, git owns its Git port and pr owns its forge port. Composition adapters implement them using provider operations through the existing host. Provider never imports a consumer's types. The allowed provider edges cover shared operation contracts. External command execution and clocks are also suitable ports. Keep project storage concrete while there is one backend. Give retention a narrow handle to the existing artifact capability. Keep domain logic concrete and substitute external adapters in tests.

## Two execution paths

### Command evidence

Today [command execution](../../../crates/orbit-engine/src/executor/automation/vcs/required/command.rs) calls [capture](../../../crates/orbit-engine/src/executor/automation/vcs/required/evidence.rs) before temporary storage expires. Both [candidate validation](../../../crates/orbit-engine/src/executor/automation/vcs/candidate_validate.rs) and [claim validation](../../../crates/orbit-engine/src/executor/automation/vcs/claim/validation.rs) reach into that same file to call `retain`.

1. Both callers request validation through the validation interface. The bound destination distinguishes claim and task evidence without a boolean mode parameter.
2. Command execution calls `CommandEvidence::capture`. It checks the invocation, confined paths, limits and digests, redacts complete text and withholds partial payloads. Preserve the distinction between absent, refused and captured evidence.
3. Validation gives the log to `Retention.retain`. It verifies cached bytes and attaches chunks before each task manifest. An uncertain write remains incomplete and is never blindly retried. No private payload reaches the published log.
4. Return the judgment and log references. Diagnostic completeness cannot turn a command failure into a pass or decide baseline equivalence. The caller owns any recovery or handoff.

### Merge and completion

[GitMerge](../../../crates/orbit-engine/src/executor/automation/vcs/pr/merge.rs) selects a local fast-forward or a PR merge. That routing decision belongs to delivery.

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

For mechanical checks, extend the [existing dependency gate](../../../scripts/architecture/check-dependency-direction.sh) with resolved module ownership and test both permitted and rejected examples above. Include nested imports, aliases and fully qualified paths. A text match alone cannot establish ownership. Keep judgments about cohesive types, utility leaves and capability scope in review. Report the rule, source path, line and offending dependency. The proposal adds no active gate.

## Acceptance and compatibility

Before moving code, inventory the [crate-root exports](../../../crates/orbit-engine/src/lib.rs) and external consumers. Separate supported external paths from internal shortcuts. Keep any required compatibility exports at the outer public boundary with a named consumer. Migrate internal callers to owner paths. Removing an externally supported path requires a separate compatibility decision.

Review a future implementation against these observable cases.

- Run the same deterministic requests through the public dispatcher. Compare outcomes, error classes, provider calls, mutation counts, audit attribution and persisted evidence with the existing behavior.
- Exercise claim and owner validation, including missing evidence, withheld partial output and an uncertain attachment. Confirm ownership checks and archive behavior remain intact.
- Exercise local holds, PR review refusal, stale heads, missing merge flags, ambiguous merges and successful settlement. Confirm a worker cannot land and a repeated observation cannot duplicate a mutation.
- Verify every dependency row and the negative cases above. Confirm existing consumers compile and that the action names and serialized formats remain stable.

The review question is whether these boundaries hold for both delivery routes and the claim path. Approval of the design and adoption of shared rules are separate decisions.

## Task References

None.
