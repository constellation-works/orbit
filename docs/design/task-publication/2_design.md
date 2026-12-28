---
title: Task Publication — Design
owner: codex
created_date: 2026-08-29
updated_date: 2026-12-12
last_validated: 2026-12-12
status: Accepted
feature: task-publication
doc_role: design
type: design
summary: Shipped contract for explicit owner publication, labelled inspection, and deliberate same-authority task recovery.
tags: [task-publication, task-artifacts, backup, git, multi-host]
paths: ["crates/orbit-store/src/migrate/task/**", "crates/orbit-registry/**"]
related_features: [task-publication, task-artifacts, remote-access, federated-mcp, host-registry]
related_artifacts: [ORB-11068, ORB-11072, ORB-11073, ORB-11074, ORB-11075, ORB-11076, ORB-11077, ORB-11110, ORB-18375]
---

# Task Publication — Design

This document specifies the shipped v1 publication protocol. `orbit workspace
publication` owns explicit binding lifecycle, while `orbit task publication`
owns publish/status, read-only inspection, and deliberate same-authority
recovery. V1 publishes one workspace's authority-owned task snapshots to one
branch-scoped lineage in a Git repository. A repository may carry several
workspaces' lineages on distinct branches; dedicating it to publication is the
recommended setup. Repository privacy remains operator-managed.
Cross-workspace aggregation, authority transfer, and multi-writer
synchronization remain deferred to [3_vision.md](./3_vision.md). Unattended
publication is limited to an optional weekly routine that ships disabled (§4).

## 1. Ownership Boundary

The workspace registry already distinguishes a declared owner from other local
or remote bindings. Task publication uses that existing ownership fact; it does
not elect a leader or infer authority from whichever machine has repository
write permission.

| Concern | Authority |
|---|---|
| Task allocation, lifecycle, relations, and comments | Declared workspace owner |
| Task bundles in `~/.orbit/tasks/workspaces/<task-workspace-id>/` | Declared workspace owner |
| Publication-repository binding and lineage | Owner machine's Orbit registry |
| Publication branch advancement | Declared workspace owner |
| Repository visibility, collaborators, and retention | Git host and operator |
| Runs, checkpoints, logs, audit, locks, reservations, and indexes | Destination host; never published |
| Source-code branches and pull requests | Existing source-repository workflow |

Only the owner may publish. Consumers do not import a fetched tree into their
live task store automatically. Consequently publication is a derived durability
channel, not replicated task-store leadership. Publication metadata records the
logical workspace ID; the owner runtime supplies the corresponding
task-workspace partition when it enumerates or restores bundles.

## 2. Publication Repository and Binding

V1 binds exactly one Orbit workspace to one publication lineage: a branch of a
publication repository, identified by a distinct publication ID. Owner-local
bindings and lineage validation landed in [ORB-11072]. A repository
may hold several lineages, so several workspaces can share it. Each lineage is
an independent authority stream. Publication reads, validates, initializes, and
compare-and-swaps only its bound branch, and never reads or writes other
branches. Repository collaborators and Git-host administrators see every
lineage's branch. Dedicating a repository to publication keeps that visibility
separate from source code and is the recommended setup; giving each workspace
its own repository also isolates workspaces from one another.

The operator provisions a private repository on the Git host. Orbit can verify
that the publication remote differs from the source remote and, before
publishing, that the bound branch carries this lineage's publication envelope or
is absent. Generic Git transport cannot prove provider-side visibility settings,
so Orbit reports privacy as operator-managed unless a provider-specific
integration can verify it.

The owner stores a machine-local binding with these logical fields:

```yaml
workspace_id: ws_orbit
source_repository_fingerprint: <portable-source-identity>
publication_remote: <remote-alias-or-url>
publication_branch: refs/heads/main
publication_id: <opaque-publication-lineage-id>
authority_machine_id: hm_example
```

The binding lives with machine-local workspace-registry state, not in a task
bundle or workspace `.orbit/config.toml`. It must not contain embedded
credentials, claim tokens, checkout paths, SSH command lines, or
credential-bearing URLs. Authentication uses SSH or an explicit `GIT_ASKPASS` bridge. Publication
isolates global and system Git configuration, so ordinary global credential helpers
are not used; [ORB-18377] supplied the supported credential path.

Both URL-form and scp-style remotes reject embedded passwords. A remote such as
`user:password@host:owner/repo.git` is credential-bearing; diagnostics mask its
userinfo as `***@host:owner/repo.git`. Ordinary SSH usernames remain supported.
Passwords containing `/` are also rejected and masked. When a scp remote has
both `:` and `/` before `@` and a host/path separator after it, that prefix is
treated as credentials even if it could be a repository path. Validation
rejects this ambiguous form, and diagnostics redact it rather than risk
exposing a password. Use an SSH URL or an ordinary SSH username for such paths.

`source_repository_fingerprint` uses the registry's portable remote identity,
not a local path. The fingerprint may need an explicit rebind when the source
repository moves or changes canonical remote; it must never drift silently.

The default publication branch is `refs/heads/main`, but the binding may select
another ordinary branch to match repository policy. Each workspace sharing a
repository needs its own branch and publication ID. Binding validation checks
publication-ID uniqueness, not branch uniqueness, so a second binding to a branch
another lineage owns is accepted and then refused at publish, when the branch's
envelope names a different workspace or publication ID. No orphan branch is
required. First initialization requires the bound branch to be absent and
creates that branch's root publication commit; other branches are never
inspected. A bound branch that exists without a valid matching publication
envelope is refused rather than adopted or overwritten.

### 2.1 Operator surface

The shipped command taxonomy keeps machine-local repository identity under the
workspace noun and task content movement under the task noun:

| Command | Contract |
|---|---|
| `orbit workspace publication bind` | Owner-only initial binding; refuses replicas, credential-bearing URLs, source-remote reuse, missing source identity, and duplicate lineage. |
| `orbit workspace publication show` | Read-only local binding and last-success inspection; repository privacy is labelled `operator-managed`. |
| `orbit workspace publication rebind` | Operator-governed explicit replacement; clears previous lineage success rather than drifting silently. |
| `orbit workspace publication remove --confirm` | Removes only owner-local binding state and never changes the remote repository. |
| `orbit task publication publish` | Operator-governed explicit validation and compare-and-swap publication; the attachment default is `fail`. |
| `orbit task publication status` | Fetches and validates the branch after a recorded success, reporting `current` or `authority-conflict`; an unused binding reports `never-published`. |
| `orbit task publication inspect` | Fetches explicit repository/pairing inputs into a consumer cache and returns task content labelled as snapshot state, never live state. |
| `orbit task publication restore --confirm` | Requires an owner destination with matching machine, workspace, and source identity; defaults to an empty destination. `--allow-identical-retry` admits only byte-identical collisions. |

The global `--workspace <selector>` chooses the binding, publisher, status, and
restore destination. Consumer inspection instead requires every pairing input
(`--workspace-id`, `--source-remote`, `--publication-id`,
`--authority-machine-id`, `--remote`, and optional branch/commit), because a
consumer need not hold an owner-local binding. Every command returns structured
JSON through `--json` or `--format json`; human inspection lists identity,
freshness, task IDs, and titles without dumping task prose. Remote diagnostics
redact credentials and local paths.

No task-publication MCP mutation is registered in v1. Omitting that surface
keeps the owner, capability, workspace-selection, and destructive-operation
checks centralized in the operator CLI until an MCP contract can preserve them.

## 3. Tree and Manifest Contract

The publication branch tree is:

```text
orbit-task-publication.yaml
tasks/
  <task-id>/
    task.yaml
    description.md
    acceptance.md
    plan.md
    execution-summary.md
    events.jsonl
    comments.jsonl
    artifacts/
      manifest.yaml
      files/**
```

`orbit-task-publication.yaml` is a publication envelope, not workspace runtime
configuration:

```yaml
format_version: 1
publication_id: <opaque-publication-lineage-id>
workspace_id: ws_orbit
source_repository_fingerprint: <portable-source-identity>
authority_machine_id: hm_example
generation: 42
published_at: 2026-08-29T00:00:00Z
task_schema_version: 1
previous_publication: <git-oid-or-null>
attachment_policy: include
task_ids: [ORB-00001, ORB-00002]
omitted_attachments: []
```

The real schema should reuse current canonical workspace, machine, task-schema,
and repository-fingerprint types. It must not contain source checkout paths,
credentials, private repository contents outside the publication tree, or Git
host access tokens.

The manifest's `generation` is monotonic within one publication lineage.
`previous_publication` must equal the parent commit after the root publication.
The Git parent remains the commit graph authority; the duplicated field makes a
detached snapshot self-describing during recovery.

## 4. Snapshot Construction

Publication is an explicit operator operation in v1. Deterministic snapshots and the attachment policy landed in [ORB-11073]. It is not part of
task-write acknowledgement: a task update commits to the canonical local store
even when the publication repository is unavailable. A routine trigger is
separately configurable and invokes the same publication boundary: a weekly
routine seeded disabled runs the `task_publication_pipeline` job ([ORB-18378]). No post-task-write
hook exists.

The owner performs these phases:

1. Resolve the exact registered workspace, verify that this machine is its
   declared owner, and load its machine-local publication binding.
2. Open a private temporary clone or Git object cache for the publication
   repository. Verify the repository/branch, publication ID, workspace ID,
   source-repository fingerprint, and authority lineage against the binding.
3. Fetch the configured publication branch and record its observed object ID,
   or confirm that the bound branch is absent during initialization.
4. Read canonical task bundles through `orbit-store` bundle APIs. Validate each
   envelope, JSONL tail, attachment manifest, size, and checksum before staging
   it.
5. Apply the configured attachment policy and write the publication envelope.
6. Build and commit the snapshot inside the private publication-repository
   cache. The source-code repository and its worktree are never checked out,
   switched, staged, or dirtied by publication.
7. Push the new commit as an exact compare-and-swap of the observed tip onto
   the configured branch. The update succeeds only when that ref still names the
   observed object, or is still absent after a verified absent-branch
   initialization. The refspec is not force-prefixed, so a matching expected
   object cannot replace non-fast-forward history.
8. Record the successful generation and commit ID in owner-local publication
   state. Failed publication does not change the last-success record.

Phases 6 through 8 are refined by the implemented transport [ORB-11074]. The
snapshot is built and indexed inside the private cache, so a re-run whose
projection is byte-identical to the branch tip creates no commit and pushes
nothing; only `generation`, `published_at`, and `previous_publication` differ
across such a re-run, and they are lineage bookkeeping rather than content.
Before pushing, the owner writes a private pending record — publication id,
workspace, branch, generation, previous publication, and the commit id it is
about to push — into `pending-publications/<commit>.yaml` in the same Orbit-owned
cache. Commit-keyed records keep a losing concurrent attempt from overwriting
the recovery evidence for a landed push.
Phase 8's "reconcile by commit ID" reads these records on the next run: an exact
branch-tip match, including generation and previous publication, is reconciled
without republishing when the owner has not recorded it. Any other unexpected
tip remains an authority conflict. Reconciliation keeps the records because
the owner saves the reconciled outcome only afterwards. A later run whose
last-success commit and generation match the remote tip removes records through
that acknowledged generation, including losing attempts. Newer records survive.
Observing a record's parent or an absent remote branch never deletes evidence: a
push may still be in flight. Unacknowledged attempts accumulate until a
subsequent success is durably recorded; deleting this cache during recovery loses
that proof.
Git transport runs without the workspace catalog lock throughout.

Task bundles have per-bundle durability rather than one workspace-wide read
transaction. A v1 publication is therefore a validated set of individually
consistent bundle observations, not a claim that every task was captured at
the same instant. A later publication converges on newer owner state.
Each bundle observation is taken under the task's canonical bundle lock, the
same lock lifecycle writes and artifact replacement hold, and its admitted
attachment bytes are copied inside that observation; the sensitivity scanner
then reads the staged copy that publishes, so a concurrent update yields the
whole old or the whole new bundle. An interrupted write's pending record is
recovered under the exclusive lock before the bundle is observed again.

## 5. Compare-and-Swap and Competing Writers

The expected branch tip from phase 3 is load-bearing. The push must fail when
the publication branch moved after it was fetched. Ordinary Git fast-forward is
not that check: deleting or rewinding the branch after observation can still
accept a descendant and recreate or advance the ref. The transport therefore
compare-and-swaps the exact observed object ID, or requires the ref to stay
absent when initialization observed that the bound branch was absent [ORB-11110].

A non-fast-forward rejection means one of the following:

- another machine is publishing as the same workspace authority;
- an operator changed the publication repository manually;
- the local authority binding is stale after an explicit ownership change; or
- the repository/branch belongs to another workspace or publication lineage.

Orbit reports an authority conflict with the observed and current commit IDs.
It does not pull, merge, replay task operations, force-push, select the newest
timestamp, or silently create an alternate branch. Publication resumes only
after the operator resolves the authority or repository-binding discrepancy.

Repository branch protection should reject force-push and deletion when the
Git host supports it. Protection is defense in depth; Orbit still enforces the
fast-forward rule client-side.

## 6. Consumers and Recovery

A consumer clones or fetches the private publication repository into an
Orbit-owned cache. It must not add files or Git state to the source-code
checkout.

### Read-only inspection

Labelled read-only inspection landed in [ORB-11075]. An inspector validates the publication envelope and bundle hashes, then renders
tasks directly from the fetched tree or a disposable index. That tree is
untrusted: checkout does not materialize symlinks, and a symlink or other
non-regular entry at the envelope or under `tasks/` is refused before its
bytes are read, so a link cannot copy a host file into the inspection result
or a restored bundle. The data is labelled
with publication time, generation, workspace, source-repository fingerprint,
authority, publication ID, and commit ID. It is never presented as live state.

### Disaster recovery

Restore is explicit and fail-closed:

1. Verify the repository and envelope belong to the requested workspace, source
   repository, publication ID, and expected authority lineage.
2. Validate publication and task schema compatibility, every included bundle,
   and every included attachment checksum.
3. Require an empty destination or a deliberate operator-selected recovery
   mode. Any non-identical live task-ID collision aborts the restore.
   Relations are preflighted before a bundle moves [ORB-40854], but the
   preflight's scope is narrower than the snapshot: it covers only the
   bundles this restore will add, never bundles already present in the
   destination and never partners an identical retry finds already there.
   A preflighted relation is refused only when its target is in neither
   that landing set nor the registry and carries a known prefix — one this
   registry has issued (its active prefix or a registered bundle's prefix)
   or one a bundle being added carries. A foreign-prefix target, under a
   prefix neither the registry nor the landing set has issued, may dangle
   and is indexed as written. A missing target on a task already in the
   destination is likewise not refused: it predates this restore.
4. Restore canonical bundles, rebuild registry indexes, and advance the local
   allocator beyond the restored IDs.
5. Report every omitted attachment; an incomplete publication cannot produce a
   "complete backup restored" result.

The `orbit-store` recovery implementation follows this contract by consuming
the inspector's validated snapshot, staging bundle trees, and rolling back
bundle publication, registry indexing, and allocator advancement as one
recovery operation [ORB-11076]. Exact-content
retries require the explicit identical-retry mode and do not replay bundle
streams or advance the allocator. They also do not re-preflight bundles
already present byte-identically: a retry with nothing left to add
preflights nothing, and a partial retry preflights only the bundles it
still adds, whose targets the already-present bundles resolve through the
registry.

The existing task importer's `renumber` policy remains useful for migration
between unrelated registries. It is not valid for same-authority recovery,
because changing task IDs would break commit, relation, and audit references.

## 7. Privacy and Attached Artifact Policy

A dedicated private repository separates task visibility from source-code
visibility. It does not provide end-to-end encryption, secret classification,
guaranteed erasure, or protection from repository collaborators and Git-host
administrators. Orbit must not advertise stronger privacy than the Git host and
operator configuration can prove.

Core task records and attached files have different exposure and growth risks.
Before first publication, the operator selects one attachment policy:

| Policy | Behavior |
|---|---|
| `fail` | Refuse publication when any attached artifact exists. Safest default until the operator makes an exposure choice. |
| `include` | Publish admitted attachment bytes after path, type, per-file, total-size, deny-pattern, and sensitivity checks. |
| `omit` | Publish the core task record without its attachment manifest/files and record every omitted logical path, size, and hash in the publication envelope. The snapshot is explicitly incomplete. |

The publication layer enforces its own limits. The tool-level artifact upload
limit is not sufficient because imports and future writers may have different
limits. At minimum policy includes:

- maximum bytes per file and per publication;
- canonical relative-path validation;
- deny patterns for credentials, environment dumps, private keys, and known
  secret-bearing outputs;
- an explicit response to a sensitivity scanner failure or unavailable scanner;
- deterministic reporting of included and omitted bytes.

`omit` must build a valid publication projection rather than leave a manifest
pointing at absent blobs. Recovery preserves and reports the omission ledger.

Git history is durable. Deleting an attachment in a later snapshot does not
remove its older blob. If a secret is published, Orbit reports that history
rewrite and credential rotation are operator incidents; it must not claim that
deleting the current tree erased the data.

## 8. Failure Semantics

| Failure | Required behavior |
|---|---|
| Publication repository unavailable or Git authentication fails | Leave canonical tasks and last good publication untouched; report publication failure. |
| Publication remote equals the source-code remote | Refuse binding; the publication remote must differ from the source remote. |
| Bound branch exists without a matching publication envelope | Refuse initialization, adoption, and overwrite. Other branches are not inspected. |
| Workspace, source fingerprint, publication ID, or authority lineage differs | Stop with a binding conflict; do not import, publish, or rebind implicitly. |
| Bundle, JSONL, manifest, size, or checksum validation fails | Create no commit and push nothing. Name the affected task/path without exposing content. |
| Publication branch moved | Stop with authority conflict; never merge or force. |
| Unsupported newer publication schema | Consumer fails with the supported and observed versions; fetched objects remain untouched. |
| Process exits before push | The remote remains on the last complete commit; clean private temporary state on the next run. |
| Push succeeds but local success recording fails | Re-fetch and reconcile by commit ID before publishing again. |
| Attachment policy rejects bytes | Fail the whole publication unless the operator explicitly selected `omit`. |

## 9. Concerns & Honest Limitations

- A shared publication repository exposes every lineage's branch to its
  collaborators and Git-host administrators, so workspaces that share one
  repository are not isolated from each other's task content. Branch-scoped
  lineages keep each authority's compare-and-swap stream independent. Where that
  isolation matters, one repository per workspace remains the recommended setup;
  sharing trades it for fewer repositories to provision.
- Git privacy is operator-managed unless a provider integration can verify it.
  A repository accidentally made public exposes every retained publication.
- Publication improves remote durability but is not a complete Orbit backup.
  Audit events, job-run history, claims, reservations, logs, indexes, host
  identity, and runtime configuration remain outside the repository.
- Repository deletion, retention policy, credential loss, or host-side garbage
  collection can remove the only off-host publication unless the operator
  maintains another backup.
- Snapshot history grows monotonically. Git deduplicates unchanged blobs, but
  frequently replaced binary files and JSONL growth can still make fetch and
  storage expensive. V1 performs no automatic history rewrite or compaction.
- Publication freshness is policy, not correctness. An explicit or scheduled
  publisher can lag behind the canonical owner state.
- Per-bundle reads do not create a globally atomic task-store snapshot.
- A read-only consumer cannot continue mutating tasks while the owner is
  offline. That capability requires explicit authority transfer or a new
  multi-writer design.
- Source-repository moves may require an explicit fingerprint rebind even when
  the logical workspace is unchanged.
- V1 has no sensitivity-scanner integration. `include` therefore refuses an
  attachment unless the operator deliberately passes
  `--allow-unscanned-attachments`; size limits and built-in plus operator deny
  patterns still apply. `fail` remains the default and `omit` records incomplete
  recovery state.
- The operator CLI and the disabled-by-default routine are the only publication
  entry points. MCP publication/restore, authority transfer, and multi-writer
  sync are deferred.

[ORB-11068] specified the original protocol, [ORB-11077] shipped its operator workflow, and [ORB-18375] added branch-scoped lineages in shared repositories.

## Task References

- [ORB-18377] — supplied isolated Git authentication through SSH or an explicit askpass bridge.
- [ORB-18378] — seeded the disabled weekly publication routine.

- [ORB-11068] — specified the proposed dedicated private task-publication repository protocol.
- [ORB-11072] — implemented owner-local publication bindings and lineage validation.
- [ORB-11073] — implemented deterministic publication snapshots and attachment policy.
- [ORB-11075] — implemented labelled read-only publication inspection.
- [ORB-11074] — implemented the owner-only Git compare-and-swap publication transport.
- [ORB-11110] — publication push compare-and-swaps the exact observed object, so a deleted or rewound branch is an authority conflict rather than a recreate-or-advance.
- [ORB-11076] — implemented fail-closed same-authority publication restore with rollback.
- [ORB-11077] — shipped binding, publish/status, inspect/restore CLI contracts and network-free end-to-end validation.
- [ORB-18375] — allowed several workspace lineages to share one publication repository; initialization and validation are scoped to the bound branch.
- [ORB-31851] — proposes retiring the legacy pending-publication reader after a fleet inventory.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
