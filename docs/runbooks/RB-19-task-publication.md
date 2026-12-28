---
id: RB-19-task-publication
type: runbook
summary: Bind a workspace to a dedicated Git repository, publish task snapshots, verify them, and recover them, including authentication and workspace-identity failures.
reader: "an operator who keeps task snapshots in a dedicated Git repository"
question: "how do I publish, check and recover task snapshots, and what do I do when that fails?"
tags: [operations, backup, recovery, git, task-publication]
paths: ["crates/orbit-cli/src/command/task/publication.rs", "crates/orbit-cli/src/command/workspace/publication.rs", "crates/orbit-cli/src/command/workspace/source_remote.rs", "crates/orbit-store/src/migrate/task/**"]
related_features: [task-publication, task-artifacts, host-registry]
related_artifacts: [ORB-11077, ORB-11142, ORB-11145, ORB-11426]
last_validated: 2026-10-25
created_date: 2026-08-31
---

# Publish Orbit Tasks to a Dedicated Repository

Set the workspace, checkout and publication identifiers to publish, check or restore a task-only snapshot in a dedicated Git repository under the same authority. Use this to set up task publication, or when a publish, status, inspect or restore step fails on authentication or workspace identity.

```sh
ORBIT_WORKSPACE=ws_example
ORBIT_CHECKOUT=/path/to/source-checkout
ORBIT_PUBLICATION_REMOTE=git@example.com:backups/example-tasks.git
ORBIT_PUBLICATION_ID=pub_example_primary
```

Set these shell variables to the real values for the operation. Every command below uses them.

**On this page**

- [Check prerequisites and safety](#check-prerequisites-and-safety)
- [Inspect identity before mutation](#inspect-identity-before-mutation)
- [Choose durable authentication](#choose-durable-authentication)
- [Bind the publication repository](#bind-the-publication-repository)
- [Publish safely](#publish-safely)
- [Verify the snapshot](#verify-the-snapshot)
- [Inspect and recover a publication](#inspect-and-recover-a-publication)
- [Diagnose failures](#diagnose-failures)
- [Move the source repository](#move-the-source-repository)
- [What publication covers](#what-publication-covers)
- [Terms](#terms)
- [Related references](#related-references)

<a id="prerequisites-and-safety"></a>

## Check prerequisites and safety

Before binding a workspace, prepare:

- a registered local **owner** checkout, not a replica;
- one Git repository dedicated to task publication;
  - it may be shared by several Orbit workspaces, each bound to its own branch and publication ID;
  - the bound branch for this workspace must not exist yet, or must already carry this lineage;
- provider-side private visibility, collaborators, retention, and branch protection;
- working SSH or HTTPS credentials for that repository; and
- the logical workspace selector returned by `orbit workspace list --all --format json`.

Orbit cannot prove provider-side privacy or erase retained Git history. Never reuse the source repository as the publication destination, put credentials in the remote URL, or assume that a private repository makes every attachment safe to publish.

Use the stable logical `ws_*` ID or registered workspace name for `ORBIT_WORKSPACE`. A linked worktree or migrated checkout can use a different runtime task partition internally. That is not a second logical workspace and is not a reason to rebind publication. Publication commands honor the selected logical identity after ORB-11142.

## Inspect identity before mutation

Establish the binary, source repository, workspace registration, and existing binding before changing anything:

```sh
command -v orbit
orbit --version
git -C "$ORBIT_CHECKOUT" remote get-url origin
orbit workspace list --all --format json
orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
```

The global `--workspace` option must precede `workspace publication` or `task publication`. Continue only when the selected registration names the intended owner checkout and source remote. A missing binding is expected during first setup.

If the source repository itself moved, go to [Move the source repository](#move-the-source-repository) instead.

## Choose durable authentication

### SSH

SSH is the simplest durable choice for unattended publication. Use a non-credential-bearing SSH remote and verify that the current process can reach the Git host before binding. Agent or key configuration remains an operator responsibility and must not be embedded in the binding.

```sh
git ls-remote "$ORBIT_PUBLICATION_REMOTE"
```

An empty result with exit status 0 is valid for a new empty repository.

### HTTPS with a persistent askpass bridge

Publication deliberately ignores system and global Git configuration, including helpers installed by `gh auth setup-git`. The supported HTTPS path is an explicit `GIT_ASKPASS` executable.

Orbit passes through `GIT_ASKPASS`, `PATH`, `HOME`, `XDG_CONFIG_HOME`, `GH_CONFIG_DIR`, `GH_TOKEN` and `GITHUB_TOKEN` when set, so the bridge can use the service account's existing GitHub CLI authentication.

SSH publication can instead use `SSH_AUTH_SOCK`, `GIT_SSH` or `GIT_SSH_COMMAND` and that account's SSH configuration. Orbit sets `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never`. Neither path may require a TTY or an unlock prompt.

For GitHub HTTPS, authenticate `gh` once as the account that runs Orbit, with write access to the dedicated publication repository. Replace `OWNER/WORKSPACE-tasks` with your empty repository. If already bound, verify the remote with `orbit workspace publication show` and skip step 1.

1. Bind the publication repository:

   ```sh
   orbit workspace publication bind \
     --remote https://github.com/OWNER/WORKSPACE-tasks.git \
     --publication-id pub_my_tasks
   ```

2. Authenticate `gh`:

   ```sh
   gh auth login --hostname github.com
   gh auth status --hostname github.com
   ```

3. Create the askpass bridge:

   ```sh
   mkdir -p "$HOME/.local/libexec"
   cat > "$HOME/.local/libexec/orbit-publication-askpass" <<'ASKPASS'
   #!/bin/sh
   case "$1" in
     *"Username for 'https://github.com'"*) printf '%s\n' x-access-token ;;
     *"Password for 'https://x-access-token@github.com'"*)
       exec gh auth token --hostname github.com ;;
     *) exit 1 ;;
   esac
   ASKPASS
   chmod 700 "$HOME/.local/libexec/orbit-publication-askpass"
   ```

4. Point Orbit at the bridge, then publish and check:

   ```sh
   export GIT_ASKPASS="$HOME/.local/libexec/orbit-publication-askpass"
   export LC_ALL=C
   orbit task publication publish
   orbit task publication status
   ```

The bridge contains no token and sends the token only through Git's credential pipe. Keep credentials out of URLs, command arguments and diagnostic output. Do not enable shell tracing in the bridge.

The bridge only answers prompts for `github.com`. Use a separate host-scoped bridge for another provider.

Publication disables Git tracing and withholds transport stderr, because helpers and servers can echo credentials there. Diagnose a transport failure by checking `gh auth status`, repository access and the service environment.

### Run the bridge from a service

For a clock-tick or systemd run, keep the bridge at its persistent absolute path. Set `GIT_ASKPASS` and `LC_ALL=C` in the **Orbit service's** environment, not just an interactive shell. For example, a user-service drop-in can contain:

```ini
[Service]
Environment=GIT_ASKPASS=%h/.local/libexec/orbit-publication-askpass
Environment=LC_ALL=C
```

Then:

1. Reload and restart the installed service after applying its drop-in.
2. Ensure its `PATH` includes `gh`, or use its absolute executable path in the bridge.
3. Ensure its `HOME`, `GH_CONFIG_DIR` and credential store are accessible without an interactive keyring unlock.
4. If using a token environment variable, provision it through the service's private credential mechanism. Do not put its value in a unit file or command line.
5. Verify `publish` and `status` from that same service account and environment with stdin closed before relying on a scheduled run.

## Bind the publication repository

Bind from any checkout only when `--workspace` explicitly selects the declared owner:

```sh
orbit --workspace "$ORBIT_WORKSPACE" workspace publication bind \
  --remote "$ORBIT_PUBLICATION_REMOTE" \
  --publication-id "$ORBIT_PUBLICATION_ID" \
  --branch refs/heads/main \
  --json

orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
```

The binding is machine-local. It records the logical workspace, portable source identity, publication remote, branch, publication lineage, and authority machine. It must not contain credentials or checkout paths.

The bind and show operations do not contact the remote. Add the persistent `GIT_ASKPASS` environment assignment later to publish, status, inspect, and restore commands that use HTTPS.

Use `workspace publication rebind` only to deliberately replace the lineage. Use `workspace publication remove --confirm` only to remove local binding and last-success state. Neither operation deletes or rewrites the remote repository.

## Publish safely

The attachment policy is an explicit exposure decision:

| Policy | Behavior | When to use it |
| --- | --- | --- |
| `fail` | Refuses the entire publication if any attachment exists. | First attempt and strict no-attachment workspaces. |
| `omit` | Publishes core task records plus an omission ledger. | Safe publication when attachments exist but are not approved. |
| `include` | Applies size and deny-pattern limits, then includes admitted bytes. | Only after deliberate content review and scanner policy approval. |

Start with the fail-closed default so Orbit inventories any blocking attachment without publishing a partial policy choice:

```sh
orbit --workspace "$ORBIT_WORKSPACE" task publication publish \
  --attachments fail \
  --json
```

If known attachments are not approved for Git storage, publish only the core task records:

```sh
orbit --workspace "$ORBIT_WORKSPACE" task publication publish \
  --attachments omit \
  --json
```

### Include attachments only after review

The store exposes an attachment sensitivity-scanner hook, but the current Orbit CLI does not configure a scanner. `include` therefore refuses attached bytes unless the operator deliberately adds `--allow-unscanned-attachments`. Repository privacy is not a substitute for reviewing those bytes.

If a secret ever reaches Git history, rotate the credential and perform provider-side history remediation. Deleting it from the latest commit is not erasure.

### Where publication works

Publication uses an Orbit-owned cache. It does not check out, switch, stage, or change the source-worktree branch.

### If a push lands but the local record fails

If a push lands but saving the local success record fails or is interrupted, retry the same publish command. Orbit uses private recovery evidence keyed by commit to report `reconciled` without another push, even after a concurrent attempt loses its compare-and-swap.

Repeated retries keep this evidence until a later publish observes the durably recorded success. That publish prunes records through the acknowledged generation, and newer attempts remain.

Preserve the owner's `state/task-publication/` cache while recovering a lost success save. Legacy single-file recovery records are still recognized. An unrelated remote tip continues to require authority resolution.

## Verify the snapshot

After every publish, compare the owner-local success record with the validated remote tip:

```sh
orbit --workspace "$ORBIT_WORKSPACE" task publication status --json
```

Success has all of these properties:

- `state` is `current`;
- local and remote generation numbers match;
- local and remote commit IDs match; and
- `incomplete_attachments` is `true` only when at least one attachment was actually omitted from the published snapshot (the snapshot's `omitted_attachments` list is non-empty). It is `false` under `--attachments include`, and under `--attachments omit` when the exported tasks had no attachments — `false` there is healthy, not a policy mismatch.

The first publish creates generation 1 and the configured branch when that branch is absent. That holds even in a repository that already holds other workspaces' publication branches, whose tips it never reads or moves. Branch creation is a compare-and-swap that fails if the branch appears first.

Later publishes advance the same linear lineage with compare-and-swap semantics.

## Inspect and recover a publication

Inspect and restore refuse embedded remote credentials before invoking Git or creating a consumer cache. This includes a token used as the HTTP(S) username with no password. Use an explicit `GIT_ASKPASS` helper or SSH authentication instead. Refusal diagnostics redact userinfo.

### Inspect a snapshot

Inspection is read-only and does not require an owner-local publication binding. Supply the expected pairing facts rather than trusting the repository to declare its own identity:

```sh
orbit --workspace <local-consumer-workspace> task publication inspect \
  --workspace-id <published-logical-workspace-id> \
  --source-remote <published-source-remote> \
  --publication-id <publication-id> \
  --authority-machine-id <authority-machine-id> \
  --remote <publication-remote> \
  --json
```

The result labels every record with publication time, generation, workspace, source identity, authority, publication ID, commit, freshness, completeness, and `render_authority: snapshot`. It is not live owner state.

These return no trusted task projection:

- a pairing mismatch;
- an unsupported schema;
- corrupt JSONL;
- changed bundle or attachment bytes;
- invalid Git lineage; and
- a symlink or other non-regular entry at the envelope or under `tasks/`. The link is refused before its target is read.

### Restore a snapshot

Restore the global `config.toml` (including its `[machine]` table) plus `workspaces.json` authority evidence first. V1 has no authority-transfer command. The selected recovery workspace must be an owner checkout whose machine, logical workspace ID, and source remote match the publication.

Start with an empty canonical task destination:

```sh
orbit --workspace <recovery-logical-workspace-id> task publication restore \
  --workspace-id <published-logical-workspace-id> \
  --source-remote <published-source-remote> \
  --publication-id <publication-id> \
  --authority-machine-id <authority-machine-id> \
  --remote <publication-remote> \
  --confirm \
  --json
```

The confirmation is mandatory. The default refuses any non-empty destination.

For an interrupted or repeated recovery, `--allow-identical-retry` admits only byte-identical task-ID collisions. One non-identical collision aborts the whole restore without renumbering or partial replacement.

Restore preflights relations before it moves or registers a bundle, and names the source task, the relation and the missing target when it refuses. The preflight covers only the bundles this restore will add — the snapshot bundles that are not already in the destination. Tasks already in the destination are not rechecked, so a dangling edge they already have is not the restore's to refuse. On an identical retry that leaves nothing to add, there is no preflight at all; on a partial retry, only the still-missing bundles are preflighted, and their relations to already-present bundles resolve through the registry.

A preflighted relation is refused only when its target resolves nowhere — not among the bundles being added and not in the task registry — and carries a known prefix: a prefix this registry has issued (its active prefix, or one carried by a registered bundle) or the prefix of a bundle being added. A target with a foreign prefix — one neither this registry nor the bundles being added has ever issued — may dangle; it is indexed as written and restore does not refuse it. For a refused known-prefix target, drop the relation at the source and publish again, or restore the target task first.

Use ordinary `task export` and `task import` with renumbering for migration between unrelated authorities.

## Diagnose failures

| Symptom | Check and response |
| --- | --- |
| Git reports that it cannot read a username, password, or terminal prompt. | Global credential helpers are intentionally isolated. Use SSH or pass a persistent `GIT_ASKPASS` bridge explicitly to the Orbit command. |
| A binding appears missing or belongs to another checkout. | Run `orbit workspace list --all --format json`, then repeat `workspace publication show` with the intended logical `--workspace` selector before changing the binding. |
| The logical `ws_*` ID differs from an internal runtime task partition. | This is supported after ORB-11142. Keep selecting the logical workspace; do not rebind or rewrite task storage to make the IDs match. |
| The publication remote is rejected during bind. | Remove credentials from the URL, confirm it differs from the source remote, and use a dedicated repository. |
| First publication finds an unrelated or non-publication commit on its bound branch. | Stop. Orbit will not adopt or overwrite that branch; bind an unused branch instead. Other branches in the same repository do not block a first publish. |
| `--attachments fail` names one or more files. | Review the named files. Use `omit` for a core-record snapshot, or use `include` only after explicit exposure approval. |
| Status reports a moved branch or authority conflict. | Stop publishing and identify the unexpected writer or stale binding. Orbit will not merge or force-push the branch. |
| The registered checkout path is genuinely stale or invalid. | Restore or re-point the checkout and run `orbit workspace init --force` from the intended repository. A different runtime partition alone is not evidence of stale registration. |

If `workspace init --force` cannot reconcile a proven stale registration, do these in order:

1. Preserve `~/.orbit/workspaces.json`.
2. Capture `workspace publication show --json`.
3. Stop active Orbit jobs.
4. Escalate before removing the workspace registration.

Deregistration can discard machine-local publication binding and last-success evidence. It does not delete the repository's `.orbit/` directory or the remote publication history.

## Move the source repository

When the source repository itself moves, do not edit the binding fingerprint or registry by hand. `workspace source-remote rebind` refuses a changed source identity while a publication binding exists.

1. Capture the `workspace publication show --json` output.
2. Remove the binding explicitly.
3. Perform and verify the source rebind.
4. If publication was configured, after the source rebind run `workspace publication bind` with the reviewed captured remote, a new publication ID, and a branch absent from that publication repository:

   ```sh
   orbit --workspace "$ORBIT_WORKSPACE" workspace publication bind \
     --remote "$ORBIT_PUBLICATION_REMOTE" \
     --publication-id "<new-publication-id>" \
     --branch "<unused-publication-branch>" --json
   orbit --workspace "$ORBIT_WORKSPACE" workspace publication show --json
   ```

   `bind` creates the missing binding; `rebind` requires an existing binding and replaces its lineage.

The new local binding starts without last-success metadata. The operation does not migrate or rewrite any existing publication snapshot. See [Rebind the source remote after a repository move](./RB-17-state-and-backup.md#rebind-the-source-remote-after-a-repository-move) for the full inspection, dry-run, verification, and rollback sequence.

### Repair a stale task pairing

Source rebinding also reconciles the task-registry source pairing. Existing raw-URL rows remain compatible. Pairing comparisons use portable host, owner and repository identity, so SSH and HTTPS URLs for the same repository compare equal. A different owner or repository still requires the audited source rebind.

If an older version already moved the registered source but left a stale task pairing, repeat `workspace source-remote rebind --remote <registered-source-url>` before binding publication. It repairs the pairing even when the source reports `unchanged`.

The workspace registration is saved first. Repeat that command after an interruption or a task-pairing write failure. Dry runs change neither pairing. Never edit either store by hand.

## What publication covers

Task publication is an explicit, task-only durability channel. It does not back up audit events, run history, claims, reservations, configuration, machine identity, or runtime caches. Keep the global-root and database backups described in [Back up and restore Orbit state](./RB-17-state-and-backup.md).

No task mutation publishes automatically. `orbit workspace init` seeds the weekly `task-publication-<workspace>` routine disabled, and `orbit workspace sync` adds it to existing workspaces disabled.

After reviewing the bound repository, credentials, and attachment policy, opt in by setting `enabled: true` in `.orbit/routines/task_publication.yaml`. It runs Sundays at 04:47 host-local time.

## Terms

- **Owner checkout:** the checkout of the machine that owns the workspace. A replica checkout cannot bind, publish or rebind. See [Terms in the state runbook](./RB-17-state-and-backup.md#terms).
- **Logical workspace:** the stable `ws_*` workspace identity, as opposed to a runtime task partition.
- **Publication ID:** the name of one workspace's lineage in the publication repository.
- **Lineage:** the linear chain of generations on the bound branch.
- **Authority machine:** the machine that owns the publication lineage.
- **Attachment policy:** `fail`, `omit` or `include`, as [Publish safely](#publish-safely) describes.

## Related references

- [Back up and restore Orbit state](./RB-17-state-and-backup.md) — complete state inventory and WAL-safe database backup.
- [Recover a corrupted database](./RB-06-database-recovery.md) — store-level disaster recovery.
- [Task publication design](../design/task-publication/1_overview.md) — authority and protocol model behind this procedure.
