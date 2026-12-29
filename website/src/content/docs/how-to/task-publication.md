---
title: Publish and restore tasks
description: "Back up a workspace's task records to a Git repository you control, on demand or weekly, and restore them after losing the machine."
reader: "an operator who wants the backlog to survive losing the machine"
question: "how do I back up my task records to a Git repository, and restore them?"
---

Bind a Git repository you control, then publish: Orbit pushes a snapshot of one
workspace's task records there, so the backlog survives losing the machine. It
covers task records only. For audit events, run history and configuration, see
[Back up and move Orbit state](/how-to/state-and-backup/).

:::tip[Let your agent do it]
Ask your agent to **back up this workspace's tasks to `<repository URL>`**. The
`orbit-setup` skill binds the repository, publishes a first snapshot, and
checks that it landed. Ask the same way to publish again or to restore.
:::

## What you need

- A private Git repository used only for task publications, reachable over
  SSH or HTTPS. Task text can hold sensitive detail. Orbit refuses the source
  repository itself and any URL with credentials in it.
- The workspace's owner checkout, not a
  [replica](/how-to/distributed-drain/), with a Git `origin` remote. Orbit
  identifies the source repository by that remote.

## Publish

From the workspace's checkout:

```bash
orbit workspace publication bind \
  --remote git@example.com:backups/my-tasks.git \
  --publication-id pub_my_tasks
orbit task publication publish
orbit task publication status
```

`bind` runs once. It records the binding on this machine and contacts
nothing. Each `publish` that finds changed tasks adds a snapshot to the same
history, and it never force-pushes over another writer. `status` should report
`current`.

By default, `publish` refuses if any task has an attachment, and lists them.

| Flag | Effect |
|---|---|
| `--attachments omit` | Publishes the task records without attachments. |
| `--attachments include --allow-unscanned-attachments` | Publishes attachments within size and deny-pattern limits. Review their content first: Orbit has no scanner. |

## Scheduled publication

`orbit workspace init` seeds a weekly [routine](/how-to/recurring-work/),
`task-publication-<workspace>`, disabled. `orbit workspace sync` adds it, also disabled, to a workspace that
lacks it. Check your binding and unattended credentials first. Enabling is
operator-only and audited; an agent session is refused. Do not edit `enabled`
in the routine's YAML by hand, which skips both. Enable the routine with the
name from `orbit routine list`:

```bash
orbit routine enable task-publication-<workspace>
```

The routine runs Sundays at 04:47 host-local time, skips missed runs, and
always omits attachments. Replicas never run it. To run the same job now:

```bash
orbit run job task_publication_pipeline --wait
```

| Situation | Result |
|---|---|
| The workspace has no binding | The run succeeds with `skipped: publication_unbound`. |
| Nothing changed | `status: unchanged`, no new commit. |
| An authority conflict or an authentication failure | The run fails with the publisher's error. |

A scheduled run reads credentials from the clock service's environment, not
your shell. Set them up as shown under
[Authenticate unattended HTTPS publication](#authenticate-unattended-https-publication).

## Share one repository across workspaces

Bind each workspace to the same repository with its own branch and its own
publication ID:

```bash
# From each workspace's owner checkout, with that workspace's values:
orbit workspace publication bind \
  --remote git@example.com:backups/all-tasks.git \
  --publication-id pub_my_workspace \
  --branch ws/my-workspace
orbit task publication publish
```

Publishing reads and writes only its own branch. If that branch already
exists and is not this workspace's publication, publishing refuses and
changes nothing. Orbit does not check the rest of the repository, so keep it
dedicated to publications.

## Replace a publication binding

Use `rebind` when a workspace already has a binding and you deliberately
want to replace its lineage: the publication repository was replaced or
moved, or the binding points at the wrong repository, branch, or
publication ID. It swaps the binding in one step, so publication stays
configured. `rebind` requires an existing binding and refuses without one,
telling you to run `bind` first. To leave a workspace with no binding —
for example before a source-remote rebind — use
`orbit workspace publication remove --confirm` instead, as in
[Rebind a moved source Git remote](/how-to/workspace-maintenance/#rebind-a-moved-source-git-remote).

From the workspace's owner checkout, check the current binding, then
rebind:

```bash
orbit workspace publication show
orbit workspace publication rebind \
  --remote git@example.com:backups/my-tasks.git \
  --publication-id pub_my_tasks_v2 \
  --branch ws/my-workspace
orbit task publication publish
orbit task publication status
```

`--remote` and `--publication-id` are required. `--branch` is optional
and defaults to `main`; give a short branch name or its `refs/heads/`
form. Orbit refuses any other ref.

Rebind applies the same checks as `bind`:

- Run it from the workspace's owner checkout on the declared owner
  machine. A replica checkout is refused.
- The workspace needs its registered source remote. Rebind re-records
  that source identity and the owner authority with the new binding.
- The remote must be a credential-free Git URL over SSH or HTTPS, as in
  [What you need](#what-you-need). A local path, a checkout-local alias,
  or a URL with credentials is refused, as is a remote equivalent to the
  workspace's source repository.
- The publication ID must be unused by any other workspace on this
  machine. If you change `--remote` to a different (non-equivalent)
  repository after any prior `orbit task publication publish` attempt
  — including a failed first publish, before any snapshot lands —
  you must use a fresh `--publication-id`, because `publish`
  initializes and pins the local bare publication cache to the bound
  remote before it contacts that remote, and the next `publish`
  refuses a mismatched remote. Reusing the ID is fine before any
  publish attempt, or when only `--branch` changes. An equivalent
  spelling (for example SSH versus HTTPS) of the same repository is
  matched as equivalent, but reusing the ID to switch spellings after
  a prior publish attempt works only if the cache check updates the
  cached `origin` URL to the new spelling; otherwise the cached
  `origin` stays pinned to the earlier spelling, so switching
  between SSH and HTTPS spellings after a prior publish attempt
  also requires a fresh `--publication-id`.
- The branch must be an ordinary `refs/heads/*` branch.

`rebind` changes only this machine's record. It contacts no remote,
needs no confirmation, and deletes or rewrites nothing in either the old
or the new repository — old snapshots stay where they are. It clears the
last-success generation and commit, so `status` no longer reports the
old lineage as `current` and the next `publish` starts a new lineage.
Point `rebind` at a branch that is absent from the target repository, or
that already holds this workspace's new lineage: publishing to a branch
that already exists and is not this workspace's publication refuses and
changes nothing.

## Authenticate unattended HTTPS publication

Publication ignores system and global Git configuration, including helpers
installed by `gh auth setup-git`. It must never need a terminal or an unlock
prompt.

- **SSH:** publication uses `SSH_AUTH_SOCK`, `GIT_SSH` or `GIT_SSH_COMMAND`
  and the account's SSH configuration.
- **HTTPS:** point `GIT_ASKPASS` at an executable that answers Git's prompts.
  Orbit passes `GIT_ASKPASS`, `PATH`, `HOME`, `XDG_CONFIG_HOME`,
  `GH_CONFIG_DIR`, `GH_TOKEN` and `GITHUB_TOKEN` through to Git.

For GitHub over HTTPS, sign `gh` in once as the account that runs Orbit, with
write access to the publication repository. Bind the workspace with the
repository's `https://` URL as in [Publish](#publish). Then create the bridge
and publish:

```bash
gh auth login --hostname github.com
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
export GIT_ASKPASS="$HOME/.local/libexec/orbit-publication-askpass"
export LC_ALL=C
orbit task publication publish
orbit task publication status
```

The bridge holds no token and answers only for `github.com`. Write a separate
bridge for another provider. Publication withholds Git's transport errors
because they can echo credentials, so diagnose a failure with
`gh auth status`, repository access, and the service environment.

For scheduled runs, set both variables in the Orbit service's environment,
not only in your shell. Do not put a token value in a unit file or on a command
line. A systemd user-service drop-in can contain:

```ini
[Service]
Environment=GIT_ASKPASS=%h/.local/libexec/orbit-publication-askpass
Environment=LC_ALL=C
```

Restart the service afterwards. Its `PATH` must include `gh`, and its
credential store must open without an interactive keyring unlock. Before you
rely on the schedule, run `publish` and `status` from that service account's
environment.

## Restore

Restore puts a snapshot back into an empty task store on the same machine
identity. First restore the global `config.toml` and `workspaces.json`, then
pass the facts that identify the snapshot:

```bash
orbit task publication restore \
  --workspace-id <ws_id> \
  --source-remote git@example.com:team/my-repo.git \
  --publication-id pub_my_tasks \
  --authority-machine-id <machine-id> \
  --remote git@example.com:backups/my-tasks.git \
  --confirm
```

Add `--branch` when the workspace published to a branch other than `main`,
and `--commit` to restore an exact snapshot instead of the branch tip.
`orbit task publication inspect` takes the same flags without `--confirm` and
shows a snapshot without adopting it.

Restore refuses a destination that already has tasks. It never renumbers or
partly replaces anything. To retry a restore that stopped partway, add
`--allow-identical-retry`: it proceeds only when every task already present is
byte-identical to the snapshot's, and refuses any that differ. To move tasks to a different machine or workspace,
use export and import: see
[Restore tasks, or move them](/how-to/state-and-backup/#restore-tasks-or-move-them).

## When something is wrong

| Symptom | What to do |
|---|---|
| Git asks for a username or password. | Set the `GIT_ASKPASS` bridge in the service environment, or configure unattended SSH. |
| The first publish finds unrelated history on its branch. | Stop. Orbit won't adopt a branch it didn't create for this workspace. Bind an unused branch. |
| `status` reports a moved branch or an authority conflict. | Stop publishing and find the other writer or the stale binding. |

If the workspace's own repository moves to a new Git remote, remove the
publication binding before you rebind it: see
[Rebind a moved source Git remote](/how-to/workspace-maintenance/#rebind-a-moved-source-git-remote).
