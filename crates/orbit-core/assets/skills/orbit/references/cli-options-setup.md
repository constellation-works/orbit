# CLI option details: setup, diagnosis and upgrades

What an option does beyond its one line of help. Each entry names the subcommand, then the option. An option that is
not here has nothing to add to `orbit <command> --help`, which also lists the accepted values.

## Contents

- [`orbit config`](#orbit-config)
- [`orbit doctor`](#orbit-doctor)
  - [`orbit doctor artifact-blobs`](#orbit-doctor-artifact-blobs)
- [`orbit init`](#orbit-init)
- [`orbit migrate`](#orbit-migrate)
- [`orbit update`](#orbit-update)
- [`orbit workspace`](#orbit-workspace)

## `orbit config`

- `browser-kit install --with-deps`: Linux: install Chromium's system libraries with sudo (`playwright install-deps
  chromium`).
- `get --scope <SCOPE>`: Read the layered effective config, or resolve one file in isolation. Resolving one file
  includes built-in defaults for keys that file omits. Also on `orbit config show`.
- `set <VALUE>`: Value to set, parsed as a TOML literal, else stored as a plain string. Bool, int, float and array
  values parse as TOML; a value that does not parse is stored as a plain string.
- `set --seed-from-global`: When the workspace config.toml doesn't exist yet, seed it from the current global config
  before applying this edit.
- `set --fresh`: When the workspace config.toml doesn't exist yet, start from an empty document before applying this
  edit.
- `show --all`: List every key, including unconfigured advanced keys and unset sections. Also shows the Paths, Crew
  purposes and Review summaries.

## `orbit doctor`

The default report lists findings in one line each.

- `--all`: Run all regular checks and print the full table.
- `--check <name>`: Show one check's full message and next step.
- `--deep`: Run deferred checks and scan every database page with SQLite quick_check.
- `--json`: Run all regular checks and emit the complete rows for scripts.
- `--fix-stale-locks`: Clear dead holder records under the lock, preserving lock files, before diagnosing the
  workspace.
- `--fix-stale-task-locks`: Release only task reservations whose owner/task state is conclusively inactive.
- `--fix-state-directory-permissions`: Restrict writable Orbit state directories to owner-only access (Unix only).
  Excludes run worktrees, Cargo target trees, and child symlinks.
- `--fix-stale-artifacts`: Retire deprecated skills, jobs, activities, auto-tasks and routines Orbit wrote. Locally
  modified ones are preserved, not deleted.
- `--fix-orphan-task-stores`: Delete orphaned task-store partitions (requires --confirm). Deletes empty unclaimed
  task-store partitions, and populated partitions whose bound checkout is absent beneath a populated, readable
  immediate parent directory (including their task bundles). Unowned or unreachable populated partitions (including
  empty, missing, or unreadable checkout parents) are never touched. Requires --confirm.
- `--fix-automation-pins`: Delete this workspace's unused state-routine attempt pins. Deletes this Orbit root and
  workspace's own pins that no consumer or live run still names. Legacy shared pins, other roots' and workspaces'
  pins, in-use pins and unrecognized refs are kept and reported. Refuses, deleting nothing, while the lock it shares
  with sweeps and other cleanups is busy.
- `--fix-retired-config-keys`: Back up config.toml and remove retired, deprecated or unknown keys. Refuses
  unmigrated strict containment, boolean `machine.worker_containment`, enabled retired review-gate keys
  (until the same file sets canonical `machine.worker_containment` or `review.timing`), and legacy
  `after-landing` policies until manually migrated.
- `--fix-missing-pr-refs`: Restore missing review-task pull request references from follower handoffs. Reads the
  owner's accepted follower handoffs and preserves claim and landing state.
- `--confirm`: Confirm a destructive repair. Required by --fix-orphan-task-stores, which deletes partition directories
  and their task bundles.
- `admission-receipts --compact`: Compact idle and settled admission receipts to permanent tombstones. Full receipts
  stay for unsettled claims and for failed or revoked claims with a preserved PR.

### `orbit doctor artifact-blobs`

The local operator can preview missing task artifact payloads. Without `--confirm`, the preview leaves files
and the invocation audit untouched and reports supplied sources that would cause confirmation to refuse.

- `--confirm --source <PATH>`: Restore byte-identical SHA-256 and byte-size matches under bundle locking and
  containment checks.
- `--confirm --acknowledge-loss --reason <TEXT>`: Record unrecoverable missing payloads as operator-acknowledged
  lost, preserving their original hash, size, metadata and task history.

You can combine both actions with one `--confirm`. Confirmed invocations are audited, and applied changes add
a task history event.

## `orbit init`

- `--force`: Reset shipped defaults atomically: config.toml outside `[machine]`, skills, activities, jobs, executors
  (including sandbox settings) and policies. Replaces customized shipped files and keeps operator-added definitions.
  Preserves bin/, tasks/, hosts.toml, workspaces.json, orbit.db, plugins
  and the `[machine]` identity. Cannot be combined with --wipe-all.
- `--wipe-all`: Delete all state in the global Orbit root (~/.orbit/), including the machine identity, then seed
  defaults with a new machine ID. Reads no stdin and always requires --confirm, --machine-name and --task-prefix;
  missing or invalid flags are refused before anything is replaced.
- `--confirm`: Confirm a destructive --wipe-all reset. Refused without --wipe-all.
- `--host-prerequisites-only`: Prepare the Linux host without creating a machine identity or writing Orbit state.
- `--skip-host-prerequisites`: On Linux, leave Bubblewrap and AppArmor setup to the host's administrator. Orbit still
  seeds `linux-bwrap` executors, and dispatch stays fail-closed until `orbit doctor providers` reports the sandbox
  ready.
- `--non-interactive`: Skip interactive prompts and never wait on stdin. config.toml is still seeded from detected
  agent surfaces, but a CI runner that pipes nothing into stdin will not hang.
- `--machine-name <MACHINE_NAME>`: Display name for this machine. Used only when no identity exists yet or --wipe-all
  replaces it. Always required with --wipe-all, and on a fresh machine with --non-interactive or --force; otherwise
  the interactive default is the OS hostname.
- `--task-prefix <PREFIX>`: Immutable task-id namespace for this machine (2-5 uppercase ASCII letters). Required
  when no identity exists yet and always with --wipe-all; an existing identity otherwise keeps its prefix. Reserved
  artifact namespaces cannot be chosen.
- `--task-id-start <N>`: Seed the local task-id allocator so the next task id is N. The counter only moves forward; a
  value below the current position is refused.
- `--human-name <NAME>`: Name of your human crew, for operator work no drain or pilot picks up. Used only when no
  human crew exists yet; otherwise the OS user is the default (offered at an interactive prompt, taken as-is without a
  terminal or with --non-interactive).

## `orbit migrate`

- `--backfill-diff-stats`: Apply pending migrations, then record diff stats for done tasks that landed before they
  were recorded.
- `--backfill-task-crews`: Apply pending migrations, then set each task's crew to its latest delivery's crew. The
  latest delivery is the latest local delivery run or claimed-leaf settlement. Only tasks where the two differ change.
- `--backfill-dispatch-effort`: Apply pending migrations, then record the launch effort of agent invocations missing
  it. Recover recorded launch effort. Full rules: [flag details](cli-flag-details.md).
- `--backfill-claimed-effort`: On a pull follower: migrate, then report claimed-leaf effort and model to the owner.
  Report settled leaf effort and model to the owner. Full rules: [flag details](cli-flag-details.md).
- `--adopt-authority <PATH>`: Record the generation authority this command runs under as the workspace's protector.
  The authority is this command's home directory, --root or ORBIT_ROOT, and PATH must name it. Applies to a workspace
  that has recorded none. Stop every orbit process using the workspace first; nothing is migrated.

## `orbit update`

- `--version <VERSION>`: Install this exact release after 0.62.0 instead of the newest published one. Releases up to
  0.62.0 are refused: their signed checksum list does not name their version.
- `--allow-downgrade`: Permit installing a release older than the running one, if it can still open this workspace's
  state.
- `--candidate <PATH>`: With --preflight: the executable an installer will rename over this one. Live processes that
  hand over to it after the rename are admitted and named, as `orbit update` and --local-candidate admit them when
  they install.
- `--local-candidate <PATH>`: Install this locally built executable instead of a published release (operator-attested,
  never a signed release).

## `orbit workspace`

- `init --ship-mode <MODE>`: Ship-pipeline mode for this workspace: `pr` or `local` (default: `pr`). Pass `--ship-mode
  local` for in-place delivery.
- `init --role <ROLE>`: Explicit local checkout role (default: the local-owner role). Use `replica --owner hm_...` to
  bootstrap a replica atomically.
- `init --owner <OWNER>`: Stable owner machine_id. Required with `--role replica` and rejected for the local-owner
  role.
- `init --task-id-start <N>`: Seed the local task-id allocator so the next task id is N. For example, hand this
  machine a disjoint id range like 10000+. The counter only moves forward; a value below the current position is
  refused.
- `init --mcp`: Set up MCP client integrations for auto-detected providers. The registered server is granted OPERATOR
  authority: governed operations such as `orbit.workflow` ship, `orbit.run` observe/resume, and `orbit.command.exec`
  become reachable through it. Bare `orbit mcp serve` and worker/agent MCP startup remain agent-only.
- `init --inject-agent-rules`: Inject (or refresh) an Orbit workflow-rules block in CLAUDE.md and AGENTS.md at the
  workspace root.
- `init --install-browser-kit`: Install the headless browser kit without asking when the repository has a web UI. Runs
  `orbit config browser-kit install` for a repository with a web-UI `package.json` dependency or HTML file. Without it,
  init asks at an interactive terminal (unless `--non-interactive`) and otherwise only says how.
- `init --non-interactive`: Skip interactive prompts and never wait on stdin.
- `init --force`: Reconcile an already registered workspace after validating its binding. Restore or reconcile the
  workspace identity. Full rules: [flag details](cli-flag-details.md).
- `init --preset <FILE>`: Apply a workspace preset file (TOML) shipped by a distribution. Apply a validated preset of
  workspace settings. Full rules: [flag details](cli-flag-details.md).
- `publication bind --remote <URL>`: Dedicated publication repository URL. Credentials and source-repository reuse are
  refused. Also on `orbit workspace publication rebind`.
- `rebind --dry-run`: Validate and report the new binding without applying it (default: apply). A dry run leaves the
  checkout binding, pending rebind record and audit log unchanged; generation admission and lock bookkeeping can still
  write.
- `sync --all`: Converge every workspace registered on this host, skipping any a live run holds. Reports one result
  per workspace.
