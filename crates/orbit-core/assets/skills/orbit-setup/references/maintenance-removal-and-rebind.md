# Maintenance: removing, re-targeting and rebinding a workspace

## Contents

- [Removing or re-targeting a workspace](#removing-or-re-targeting-a-workspace)
  - [Rebind a moved checkout](#rebind-a-moved-checkout)

## Removing or re-targeting a workspace

Choose by intent:

- **Rename a workspace:** `orbit workspace rename <old> <new>` (operator-only)
  updates the workspace's display name in place while keeping its stable `ws_*`
  id fixed and leaving every task record, comment, event, artifact, and
  publication binding untouched. The previous name is recorded in
  `retired_names` and continues resolving permanently through CLI and MCP
  selectors with a forwarding warning.
  - Host routine state (`routine_breakers`, `routine_fires`) and the workspace
    slug metadata update automatically, and a `workspace.renamed` workspace
    audit event is recorded.
- **Stop tracking, keep data:** `orbit workspace remove <workspace>` removes the
  workspace and checkout records and the local task-publication binding. It
  keeps the checkout's `.orbit/` directory and task-store partition, including
  task bundles; the publication Git repository is unchanged. It has no
  `--confirm` or `--dry-run`. Require the user's explicit authorization first.
  - To delete that data later, run `teardown` before `remove`. After `remove`,
    teardown refuses the workspace until the checkout is registered again under
    its original name; the teardown refusal itself prints only
    `orbit workspace init --name <name>`.
  - `remove` prints `orbit workspace init --name <name>` for owner checkouts and
    `orbit workspace init --role replica --name <name> --owner <owner-machine-id>`
    for replica checkouts; keep `--role replica --owner <owner-machine-id>` when
    re-registering a removed replica checkout.
- **Delete Orbit data:** `orbit workspace teardown <workspace> --confirm`
  deletes the task-store partitions bound to that checkout, Orbit-owned skill
  links under `.agents/skills/` and `.claude/skills/`, and its `.orbit/`
  directory, then deregisters the workspace. The source checkout and global
  Orbit data directory stay.
  - Without `--confirm` it prints the resolved deletion plan and refuses; there
    is no `--dry-run`. Require the user's explicit authorization and a verified
    backup or task export first.
- **Repository moved:** save the current identity with `orbit workspace
  source-remote show --json`, validate with `orbit workspace source-remote
  rebind --remote <URL> --dry-run --json`, review, then run `orbit workspace
  source-remote rebind --remote <URL>` without `--dry-run`, and update the
  checkout's Git `origin` separately.
  - The URL must be portable; credentials, local paths and remote aliases are
    refused. Rebinding changes the registered source remote and repository
    identity and reconciles the task-registry source pairing; equivalent SSH and
    HTTPS URLs compare equal. Repeat it with the registered URL to repair a
    pairing left stale by an older Orbit, even when the source reports
    `unchanged`.
  - It refuses to rewrite an existing publication binding or its lineage and
    snapshots: record and remove that binding before the move. If publication
    was configured, after the source rebind recreate it with:
    ```sh
    orbit workspace publication bind \
      --remote "<reviewed-publication-remote>" \
      --publication-id "<new-publication-id>" \
      --branch "<unused-publication-branch>"
    orbit workspace publication show --json
    ```
    Choose a fresh ID and a branch absent from the publication repository.
    `publication rebind` requires an existing binding and replaces its lineage.
  - Read [Publication](publication-bind.md) and [Multi-host](multi-host.md)
    before moving state between hosts.
- **Checkout directory moved, repository unchanged:**
  `orbit workspace rebind --path <DIR>` re-points this host at it, without
  changing the source remote. See [Rebind a moved checkout](#rebind-a-moved-checkout).

Before `remove` or `teardown`, confirm by hand that no drains, runs or claims
are live, and identify unpublished tasks; the commands do not check. Inspect
`orbit task publication status --json`; `current` does not prove every recent
task change is published. Before teardown, preserve needed task data with a
verified publication or export and back up host configuration separately, per
[Publication](publication-bind.md).

Capture `orbit workspace show --json` and
`orbit workspace source-remote show --json` before a change. After removal or
teardown, `orbit workspace list --all --json` confirms the workspace is no
longer registered here (`--all` includes replica checkouts, which the default
list hides). After a rebind, verify registration and source identity with
`orbit workspace list --all --json`, `orbit workspace show --json` and
`orbit workspace source-remote show --json`.

### Rebind a moved checkout

After the operator moves a registered Git checkout directory,
`orbit workspace rebind --path <DIR>` re-points this host's registration at the
new directory. It works on owner and replica checkouts, keeping role and owner.
It does not move files, change the source remote, or change another host; run it
on each host whose checkout moved. A changed origin is the separate
source-remote operation above. `remove` and `teardown` are not moves.

Preconditions, all before moving the directory:

- Stop the workspace's runs, settle pulled claims, and release workspace claims
  and path reservations.
- Remove retained Orbit-managed worktrees
  ([Worktree garbage collection](maintenance-worktree-gc.md#worktree-garbage-collection)).
- Move the entire repository, including `.git` and the checkout-local `.orbit`
  directory. External Orbit data roots are refused.
- Keep the host store outside the moved directory. The store, `orbit.db` under
  `~/.orbit` (or the selected `--root`), must already exist (`orbit init` and
  `orbit workspace init` both create it; if it was removed or the checkout was
  initialized by an older Orbit version, run
  `orbit tool run orbit.task.list --input '{}'` from the registered checkout
  before moving). Without it, apply and `--dry-run` both refuse with
  `workspace_rebind_host_store_required` and write nothing.
- The new path must be the checkout's primary Git root, with the registered Git
  origin and the existing `.orbit` task-store identity. A target claimed by
  another workspace is refused.

If the directory already moved and the store is missing, move it back, run the
runtime command there, move it again and rebind.

Preview first. `--dry-run` validates and reports the new binding, leaving the
registry and task-store binding, the pending rebind record and the audit log
unchanged. Generation admission and registry lock bookkeeping can still write,
so a preview does not promise an untouched host root. A missing host store is
refused earlier, before generation admission. Review, then repeat without
`--dry-run`:

```bash
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --dry-run --json
orbit --workspace <registered-name-or-id> workspace rebind --path /new/checkout --json
```

If interrupted, runtime commands refuse the workspace until that rebind
recovers: repeat the same command with the same `--path`, and finish before
starting another rebind.

Verify from the new directory:

```bash
cd /new/checkout
orbit workspace list --all --json
orbit workspace show --json
orbit tool run orbit.task.list --input '{}'
```

`workspace list --all --json` should list the workspace on this host (`--all`
is required for a replica checkout), with `repo_root` the new path and `role`
(`owner` or `replica`) unchanged. The default `orbit workspace list --json`
still shows an owner checkout. `workspace show --json` should resolve it from
the new directory, and the runtime command confirms the store opens against the
moved checkout. A successful rebind also appears in `orbit audit list --json`.
