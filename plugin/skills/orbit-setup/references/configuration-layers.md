# Configuration: layers, seeding and scheduled publication

## Contents

- [Where config lives](#where-config-lives)
- [Seeding policy](#seeding-policy)
  - [Changing an existing workspace](#changing-an-existing-workspace)
- [Scheduled task publication](#scheduled-task-publication)

`orbit config keys` and `orbit config show` expose the installed version's
keys and effective values without a source checkout. Check `orbit --version`
before applying version-dependent CLI advice. To choose values for a
repository from its own CI, build and backlog evidence, in dependency order,
follow [workspace tuning](workspace-tuning-policy.md).

## Where config lives

| Path | Scope | Created by |
|---|---|---|
| `<workspace>/.orbit/config.toml` | Workspace-local | Hand-authored, optional |
| `~/.orbit/config.toml` | Global / user | `orbit init` |

Settings inherit per key: workspace overrides global, global fills omissions,
built-in defaults fill the rest. Tables layer down to individual settings;
scalars and arrays replace wholesale, except `[consensus.tools]` and
`[consensus.decisions]`, whose entries layer by selector or decision tag: a
workspace assignment replaces that entry's global list while unrelated entries
from both files remain.

**Three security-sensitive settings do not inherit** once a workspace policy
file exists: `execution.codex.sandbox`, `execution.codex.approval_policy` and
`execution.env.pass`. If the workspace file omits one, its built-in default
applies, not the global value, so repository sandboxing does not depend on
whose machine runs it.

A file containing only `[plugin_enablement]` is stripped before layering and
is not a workspace policy layer: those three settings still inherit global
values.

```bash
orbit config show                  # effective merged view, with source provenance
orbit config show --scope global   # one physical file
orbit config get <key>
orbit config set <key> <value>
orbit config keys                  # every registered key with its allowed values; machine.id and machine.task_prefix are listed and read-only
orbit config path
```

`orbit config show` labels values by source: `workspace`, `global` or
`environment`; `workflow.default_crew` shows `environment` when
`CONSTELLATION_DEFAULT_PROVIDER` supplies it (no provider detection runs at
config load). A compiled-in default shows `default`; a key with neither shows
`unset`. `machine.id` and `machine.task_prefix` render as identity, not
settable rows.

Text rows omit file paths: see the `Layers (later wins)` banner for layer
paths, or `orbit config show --json` for per-key path provenance. Check it
before assuming a value. `orbit config show --all` includes unset advanced
keys; the defaults [below](configuration-settings-workflow.md#common-settings)
are built-ins, not necessarily this host's effective policy.

## Seeding policy

`seeding.routines` and `seeding.auto_tasks` choose which shipped defaults a
workspace carries, independently of presets. Both default to `"all"`. Set them
in `<workspace>/.orbit/config.toml`, or with `orbit config set --global` for
`~/.orbit/config.toml`. Each workspace key overrides its global counterpart; a
name list replaces the inherited list, not adds to it.

| Value | Effect |
|---|---|
| `"all"` | Seed every shipped default of that kind, including later-release additions. |
| `"none"` | Seed none of that kind. |
| A TOML name list | Seed exactly those; later additions stay excluded. Routine names are file stems such as `["worktree_gc", "store_gc"]`, not the rendered names from `orbit routine list`. Auto-task names look like `["doc-duties", "qa-sweep"]`. |

A name Orbit never shipped is refused by config loading, `orbit config set`
and seeding commands; the error names the key, bad name and shipped choices. A
name a later release retired or demoted still loads but seeds nothing. The
policy selects shipped defaults only, not user-authored or plugin definitions.

It applies to `orbit workspace init`, `orbit workspace init --force`, `orbit
workspace sync`, and the create-only seeding `orbit init` runs over registered
workspaces after an upgrade. That upgrade pass leaves existing files alone and
retires nothing; reconcile an existing workspace with workspace sync.

### Changing an existing workspace

Run from the intended registered checkout. Inspect effective values and
sources, save the current config and local definition edits before
narrowing, and review the definitions to keep. This example keeps the worktree and store garbage-collection routines and
`task_pilot`, plus two auto-tasks whose shipped defaults are disabled:

```bash
orbit workspace show
orbit config keys
orbit config show --all
orbit config get seeding.routines
orbit config get seeding.auto_tasks
orbit routine list
orbit auto-task list

orbit config set seeding.routines '["worktree_gc", "store_gc", "task_pilot"]'
orbit config set seeding.auto_tasks '["doc-duties", "qa-sweep"]'
orbit config get seeding.routines
orbit config get seeding.auto_tasks
orbit workspace sync --check --json
```

The two writes are separate, not an atomic preset; check both before
applying. `sync --check` writes nothing and exits 3 when changes are pending.
Review the whole report, including warnings and host-global asset changes,
then run:

```bash
orbit workspace sync --json
orbit config show --all
orbit workspace show
orbit workspace show --json
orbit doctor
```

- **Narrowing retires managed defaults by recorded digest.** Sync removes an
  unedited file Orbit seeded, moves a locally edited excluded default under
  `.orbit/.retired-managed/` with a warning to migrate it under a new
  user-authored name, and leaves a file Orbit never recorded alone. Save and
  review edits before sync; preservation does not keep the excluded
  definition active.
- **Widening reseeds on the next sync.** Add a name or set the key back to
  `all`, then preview and apply sync. This seeds the shipped definition, not
  the preserved edited copy. Selecting is not enabling: shipped auto-tasks
  start disabled, including `host-health`.

  The shipped `worktree-gc` and `task-pilot` routines seed enabled; other
  shipped routines seed disabled. Preserve existing enablement choices.
- **Auto-task deletion remains an opt-out.** An opt-out recorded by `orbit
  auto-task delete` survives exclusion and widening, so sync leaves that
  default absent. Include it in `seeding.auto_tasks`, then run `orbit
  auto-task restore <name>` to clear the opt-out and restore shipped content
  with the shipped `enabled` value (disabled for every default, including
  `host-health`). Restore refuses an excluded name or an existing definition.

  See [Deleting a definition](auto-tasks-deleting.md#deleting-a-definition). For routines,
  a name-list policy is the durable per-name opt-out.

**Verify the result.** `orbit config show --all` reports effective keys and
provenance. `orbit workspace show` reports both policies and the defaults left
out; JSON carries `seeding.routines`, `seeding.auto_tasks` and
`seeding.left_out`, with the last applied preset under `preset`. These
describe policy; check `orbit routine list`, `orbit auto-task list` and sync
warnings for actual definitions and enablement.

`orbit doctor` does not report excluded defaults as missing. Its
`seeding-policy` row explains non-default policies and is absent when both
keys are `all`.

To apply policy with config and plugin enables from a reviewed file, use the
[workspace preset procedure](first-run-workspace.md#workspace-presets).

## Scheduled task publication

The disabled weekly `task-publication-<workspace>` routine publishes only its
owned workspace, always omits attachments, and has no settings. Manual
publication keeps its CLI attachment policy. See
[publication-bind.md](publication-bind.md#weekly-publication-routine) for the
schedule, owner-only behavior, credentials and enablement.
