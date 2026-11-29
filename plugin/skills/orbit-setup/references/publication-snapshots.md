# Task publication: publishing, inspecting and restoring snapshots

## Publish and choose attachment exposure

```bash
orbit task publication publish --json
orbit task publication status --json
```

Publishing reads the owner's canonical tasks and validates complete bundles
before advancing the remote branch. It publishes a whole workspace snapshot,
not a task selection. Host configuration, credentials, locks, scheduler
state and execution telemetry are independent stores, excluded and not
recoverable from it; task fields and history remain task data.

| Policy | Result |
|---|---|
| `--attachments fail` (default) | Refuse a snapshot containing attachments. Use when accidental exposure must stop publication. |
| `--attachments omit` | Publish task content without attachment blobs/manifests; record an omission ledger with task ID, path, size, and hash. Recovery is explicitly incomplete. |
| `--attachments include` | Include validated attachments subject to size, path, and sensitivity checks. |

Included attachments default to 10 MiB per file and 100 MiB total
(`--max-file-bytes`, `--max-total-bytes`). Repeat `--deny-pattern` to add
rejected path globs; built-in denials cover `.env`, `.env.*`, PEM/key files,
`id_rsa` and `credentials.json`. Path, manifest, size and content-integrity
checks apply even if scanning is waived.

The shipped CLI has no sensitivity-scanner configuration, so include fails
closed unless the operator deliberately passes
`--attachments include --allow-unscanned-attachments`, which makes the data
neither safe nor private. Prefer `omit` when blobs are unnecessary; review
content and audience before opting into unchecked inclusion.

Unchanged validated content can be a no-op. New content advances a monotonic
generation by fast-forward compare-and-swap push against the observed tip. A
moved, deleted, divergent or unexpected branch is an authority conflict:
Orbit never merges snapshots, picks by timestamp or overwrites the remote.
Inspect the binding and remote evidence before repairing authority.

`status` reports `never-published`, `current` or `authority-conflict` by
comparing the owner-local last-success record with the validated remote tip.
An absent bound branch with no recorded success is `never-published`,
whatever other branches exist. **Current means publication bookkeeping
agrees, not that tasks are unchanged since.** Publish again to capture later
mutations.

## Inspect without adopting live state

Take expected identity values from the owner (e.g.
`workspace publication show --json`); an unknown repository's labels are no
authority proof.

```bash
orbit task publication inspect \
  --workspace-id <logical-workspace-id> \
  --source-remote <source-git-url> \
  --publication-id <lineage-id> \
  --authority-machine-id <owner-machine-id> \
  --remote <publication-git-url> --branch main --json
```

`--commit <full-object-id>` pins a historical commit. Inspection fetches and
validates identity, envelope, bundle content and attachment integrity, and
returns labelled content and completeness; it imports no tasks and does not
make a replica an owner. Answering from a snapshot, report commit,
generation, authority and omissions; a historic snapshot is no live answer
about task status.

## Restore deliberately

Run `orbit task publication restore` with the same identity arguments plus
`--confirm`; inspect and preferably pin `--commit` first. The destination
must be the same logical workspace, owned locally by the same authority
machine ID, with an owner checkout and matching source identity. Copying a
publication to a new host does not satisfy this; restore is not an
ownership transfer.

Recovery requires an empty destination task set by default. With
`--allow-identical-retry`, collisions must be byte-identical; divergent
records are refused, never merged or overwritten. Check
`restored_task_ids`, `already_present_task_ids`, `completeness`,
`omitted_attachments` and the projection result before claiming recovery. An
omitted-attachment snapshot stays incomplete after restore.

Task publication is one recovery artifact. Back up the global `config.toml`
(including `[machine]` identity) and other required configuration through
the operator's separate process; never rewrite machine IDs or registry files
to bypass a restore denial.
