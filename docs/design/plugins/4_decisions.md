---
title: Plugins — Decisions
owner: claude
created_date: 2026-11-15
updated_date: 2026-12-29
last_validated: 2026-12-29
status: Draft
feature: plugins
doc_role: decisions
type: design
summary: "Plugins — Decisions: why an exact-file write grant may follow a final symlink inside the worktree, a deliberate departure from STD-05 §R7, why plugin and skill schemas without a known $schema stay Draft 7, why program symlinks require explicit consent to follow, and why a grant covers the plugin's folder while a changed program outside it is only reported, a deliberate departure from STD-05 §R21"
tags: [plugins]
paths: ["crates/orbit-tools/**"]
related_features: [plugins]
related_artifacts: [ORB-25145, ORB-31382, ORB-32088, ORB-40900]
---

# Plugins — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

---

## Exact-file grants follow a final symlink inside the worktree

**Recorded:** 2026-11 · [ORB-25145]
**Code anchors:** `crates/orbit-tools/src/plugin/backend/write_file.rs::resolve_workspace_link`, `crates/orbit-tools/src/plugin/backend/sandbox.rs::PluginSandboxProfile`

### Context

`STD-05@1 §R7` says a write does not follow a symlink in its final component, and that a write refuses when what it created does not resolve to the identity that was validated. A `{{workspace}}/AGENTS.md` grant exists so the constellation `standards` sync can rewrite the managed block in a worktree's `AGENTS.md`. In Orbit's own layout that file is a symlink to `CLAUDE.md` in the same worktree, so refusing every link would refuse the case the grant is for.

### Decision

The leaf of an exact-file grant may be a symbolic link only when the call has a workspace, the link sits inside that workspace, and its canonical target is a safe regular file inside the same workspace, outside `.git` and `.orbit`. The grant is the target, never the link. Intermediate links are still refused, and so is any link whose target leaves the workspace, is missing, or lands in workspace metadata. Orbit does not write through the link itself: the plugin's write does, and the kernel grants only the checked target. Before the child starts, the spawn-time check re-resolves the requested path and refuses if it now names a different file, so a retarget between admission and spawn cannot widen the grant.

STD-05 §R9 governs state Orbit loads. The granted workspace file is repository content, so accepting a group-writable one is the task's stated requirement and is not recorded here as a deviation.

### Consequences

- The grant is decided on the physical target that the checked identity names, which keeps the check and the grant on one resolution.
- Alternative refused: refusing every link would honour `STD-05 §R7` literally but would refuse Orbit's own `AGENTS.md` layout, which is the case the grant exists for. A `{{workspace}}` directory grant minus `.git` and `.orbit` was also rejected; see [2_design.md](./2_design.md) (*Workspace root files*).
- Cost: the granted file follows whatever the worktree's link names at each admission. A checkout that retargets `AGENTS.md` changes which file is granted, and the manifest digest binds the spelled path, not the link's target in a given worktree.

## Schemas without a versioned `$schema` stay Draft 7

**Recorded:** 2026-12 · [ORB-31382]
**Updated:** 2026-12 · [ORB-31777]
**Updated:** 2026-12 · [ORB-31776]
**Updated:** 2026-12 · [ORB-31803]
**Updated:** 2027-01 · [ORB-45172]
**Code anchors:** `crates/orbit-tools/src/plugin/schema.rs::compile_validator`, `crates/orbit-tools/src/plugin/schema.rs::refuse_unresolvable_refs`, `crates/orbit-config/src/plugins.rs::compile_schema`, `crates/orbit-store/src/json_schema.rs::validate_schema_document`

### Context

Plugin tool and config schemas and stored skill output schemas compile with the `jsonschema` crate. Through 0.18 a schema with no `$schema`, or with one the crate did not recognize, was Draft 7; the workspace built without the crate's 2019-09 and 2020-12 features, so even those URIs ran as Draft 7. From 0.25 the crate defaults to Draft 2020-12 and refuses an unrecognized `$schema`. Under 2020-12 `format` is only an annotation. Array-form `items` is not dropped silently there: the pinned validator refuses it when the schema is built, because the 2020-12 meta-schema accepts only a schema at `items`, so a manifest that used it fails to load rather than admitting more inputs. `dependencies` is not dropped either: the pinned crate still applies it under 2020-12.

### Decision

Each compile site detects the draft itself and passes it explicitly: no `$schema`, an unrecognized one, or the versionless `json-schema.org/schema` URI (HTTP or HTTPS, with or without the empty fragment) compiles as Draft 7; a Draft 7, 2019-09 or 2020-12 URI compiles as that draft, with that draft's semantics. The tuple keyword depends on the draft: Draft 7 and 2019-09 take array-form `items`, and 2020-12 takes `prefixItems`, with `items` as the schema for the rest. The skill-schema check still refuses Draft 3 to 6. Apply the same rule to any new site that compiles a schema an author wrote.

### Consequences

- Existing manifests and skills keep their meaning. A schema that names 2019-09 or 2020-12 now gets that draft's semantics, including `dependentRequired` and `format` as an annotation unless the draft's format-assertion vocabulary is used. `prefixItems` is 2020-12 only: the 2019-09 validator ignores that keyword with no error, so a 2019-09 tuple must use array-form `items`. The no-error claim covers keyword validation only. Orbit's tool-schema reference preflight (`refuse_unresolvable_refs`) is draft-independent and runs before the validator is built, so it visits every subschema, `prefixItems` included: a `$ref` that resolves to nothing under an ignored `prefixItems` still refuses the plugin at load. A tuple with no unresolvable `$ref` still loads and is ignored by the validator.
- Alternative refused: taking the crate's 2020-12 default would remove the helper but would change what unversioned schemas accept without an error (a `prefixItems` tuple, for one) and would fail to load any that use array-form `items`.
- Cost: three crates each carry the same few lines of draft selection, and a schema author must write a versioned `$schema` to opt into a newer draft. The crate maps the versionless URI to its moving default (2020-12 today), which would change what a pre-upgrade document accepts, so the sites resolve it to Draft 7 themselves.

## Follow a program symlink with explicit consent

**Recorded:** 2026-12 · [ORB-32088]
**Code anchors:** `crates/orbit-tools/src/plugin/backend/followed_program.rs::resolve_checked_path`, `crates/orbit-runtime/src/host/plugin/grants.rs::HostProgramGrants`

### Context

[Plugin sandboxing §4.3](./2_design.md#43-sandboxing) pins programs to a canonical file and
requires re-consent for a changed resolution. An updater can retarget a CLI symlink and
remove the old executable between runs, leaving unattended jobs unable to use their grant.

### Decision

Amend §4.3 so the operator can name a declared bare program at enable time with
`--follow <program>`. The grant authorizes the original PATH symlink and its validated
targets. Each call checks that the plugin cannot write the link, any resolution hop or
the resulting executable and that the link stays outside the unreadable trees. The
target must meet the existing recorded-path checks. Orbit records target changes in the
grant witness and audit log. The caller's PATH never participates in refresh.

### Consequences

An operator can keep a grant usable across updater-driven changes to a trusted link.
Program grants without follow consent remain pinned.

Cost: Followed calls resolve the recorded link and take the namespace lock to publish
the current grant and host link. An MCP session needs a new sandbox when the target changes.

## A grant covers the files in the plugin's folder

**Recorded:** 2026-12 · [ORB-40900]
**Code anchors:** `crates/orbit-runtime/src/host/plugin/content.rs::verify_installed_files`, `crates/orbit-runtime/src/host/plugin/content.rs::InstalledFileGuard`, `crates/orbit-tools/src/plugin/tree_digest.rs::plugin_tree_digest`

### Context

STD-05 §R21 binds a grant to a digest of everything that decides what runs under it: the
approved file, every file loaded with it, and the program that executes it unless the running
user cannot write there. Orbit bound a grant to `plugin.yaml` only. Three ways were weighed:

- **Strict.** Every changed file or program stops the plugin until a person grants it again,
  also after `orbit plugin upgrade` or an update of a program such as `canon`.
- **Report only.** Every change is reported and nothing stops.
- **The middle way.** Orbit's own commands count as approval of the files they install, any
  other change to the folder stops the plugin, and a changed program outside it is reported.

### Decision

The operator chose the middle way. Orbit records a digest of every file in the plugin's
folder in the grant witness at install, upgrade and enable, and compares the folder with it
at load and before each call. A mismatch makes the plugin inactive and names both digests.
`orbit plugin add` and `upgrade` grant the new files when the plugin asks for no more
permissions and its previous files were granted (or its legacy record had no file digest and
the plugin was enabled), and say that the code changed. Dashboard re-enable does not grant
files. A plugin granted before this keeps running until
its next grant, and `orbit doctor` asks for one.

Two parts of STD-05@4 §R21 are not met, recorded as a waiver in `canon.toml`:

- A program outside the folder, such as one in `~/.cargo/bin`, that the running user can
  write is reported by `orbit doctor` when it changes, not refused.
- The files are compared just before the backend starts, not run from the verified bytes, so
  a file changed in the short moment between the two still runs once.

### Consequences

Changed code no longer runs under an old grant unnoticed, and an ordinary upgrade or a
program update needs no extra step. Moving `canon` and `scribe` to a folder only root can
write would remove the first part of the waiver.

Cost: Each load and each call reads and hashes the whole plugin folder, measured at 1 to 11 ms
per plugin. A plugin that writes in its own folder switches itself off and must use its state
directory instead.

## Task References

- [ORB-40900] — bound a grant to a digest of every file in the plugin's folder.
- [ORB-32088] — added per-program consent to follow a PATH symlink.
- [ORB-25145] — extended the exact-file write grant to a workspace root file that is a symlink inside the worktree, with the spawn-time re-check and conformance file creation.
- [ORB-31382] — upgraded `jsonschema` to 0.64 and kept Draft 7 for schemas without a known `$schema`.
- [ORB-45172] — upgraded `jsonschema` to 0.68; the Draft 7 selection above is unchanged.
- [ORB-31776] — kept Draft 7 for the versionless `json-schema.org/schema` URI the crate maps to its moving default.
- [ORB-31777] — corrected the decision's 2019-09 and 2020-12 keyword claims.
- [ORB-31803] — scoped the Draft 2019-09 `prefixItems` no-error claim to keyword validation and recorded that the reference preflight still walks `prefixItems`.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
