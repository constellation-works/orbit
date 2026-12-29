# Auto-tasks: managing definitions and granting tools

## Contents

- [Managing definitions](#managing-definitions)
  - [Granting tools to every minted task](#granting-tools-to-every-minted-task)

## Managing definitions

```bash
orbit auto-task list                    # definitions with schedule and state (--all: plugin-off too)
orbit auto-task show <name>
orbit auto-task update <name> --cron "0 9 * * 2"   # present fields only
orbit auto-task enable|disable <name>   # the kill-switch — preserved, not deleted
orbit auto-task mint <name>             # mint one right now
orbit auto-task remove <name> --reason "<why>"   # remove it for good
orbit auto-task restore <name>          # reinstate a removed shipped default
```

An agent may only tighten a review Orbit ships (`code-review`,
`delivery-code-review`, `full-code-review`, `security-review`): switch it on,
run it more often, or append the parts of the bundled body it omits. Every
other change, adding a definition under its name, removing it and waiving a
failed batch (`update --waive-batch`) are operator only, on every surface. An
agent is refused, nothing changes, and the refusal names the operator's
command.

In a linked worktree, `show` and `list` inspect checkout-local candidate
definitions first and fall back by name to the registered workspace's catalog.
`show` reports the root and file that supplied the body; settings and plugin
provenance come from that same catalog. A disabled or invalid local definition
does not expose a shared replacement. Inspection accepts `.yaml` and `.yml`
(case-insensitive) and reports the actual path.

If several files in one catalog share a name, `show` refuses the ambiguous
lookup, and the scheduler, `list` and `orbit doctor` report each as a load
error and fire none until one remains. Writes and `mint` still require the
canonical `<name>.yaml` and keep their checkout scope; inspecting a shared
definition does not authorize changing or minting it from a worktree.

An empty worktree catalog can be a Linux sandbox write anchor and does not hide
workspace definitions. `orbit doctor` diagnoses both catalogs with their own
settings and manifests.

On a shipped default, `enable`, `disable` and `update` of settings fields (`enabled`, the
schedule, dedupe, the operator's granted tools, and the template's crew,
priority, complexity and added tags) are stored in
`.orbit-auto-task-settings.json` under `.orbit/auto_tasks/` and applied over the bundled
body, which keeps receiving upstream fixes on `orbit workspace sync`.

Changing any other field forks the definition: Orbit preserves the file as
written, stops refreshing it, and `show` reports `body: forked` with the
differing fields. `orbit workspace sync` moves an older fork differing only in
settings back under management.

On the edit that first forks a shipped default, `orbit auto-task update` and
`orbit.auto_task` action `update` report the body fields, that future releases
no longer update the definition, and the restore command
(`orbit auto-task remove <name> && orbit auto-task restore <name>`). JSON and
tool responses carry this under `forked` (`fields`, `effect`,
`restore_command`). Settings-only edits, further edits of a fork, and edits of a seeding-excluded default omit it.

### Granting tools to every minted task

A task's `granted_tools` is an operator's grant, and a minted task has no
operator at mint time, so put the grant on the definition:

```bash
orbit auto-task update <name> --granted-tools orbit.search
orbit auto-task show <name>
```

Each scheduled fire and manual `mint` copies the list to the new task's
`granted_tools` and records a `granted_tools_changed` history entry. It is the
definition's top-level `granted_tools`, beside `template`, not a template field:
a `template` replacement or flag edit never changes it. `--granted-tools ""`
clears it; `orbit auto-task add` takes the same flag.

Compatibility: an older binary refuses a definition or settings file that sets
`granted_tools`. Upgrade every host before setting a grant, then inspect it with
`orbit auto-task show <name>`.

Only an operator session may supply the field. Any other caller, including an
agent's `orbit.auto_task` call or a mutation proposal, is refused naming the
missing operator authority, never silently stripped. Names are checked like a
task's grant: exact canonical names of agent-facing, enabled tools, never an
operator-only tool. A minted task with a grant runs only on the owner host.

What a grant lets the task's `agent_implement` run do is in the installed Orbit
skill [task-fields-tools](../../orbit/references/task-fields-tools.md).

The definition file is per-user checkout state. Orbit checks authority on `add`
and `update`, not on a hand edit of the YAML, so guard it like the rest of
`.orbit/`.

Tool names from before tool families (`orbit.task.artifact.put` rather than
`orbit.task.artifact:put`) are upgraded automatically. On the first open after
an upgrade, Orbit rewrites them in every stored auto-task definition (managed,
forked or workspace-local), in tasks' `required_tools` and `granted_tools`, and
in installed plugins' `permissions.orbit_tools`, and again whenever a mint,
scheduler tick or dispatch finds an old name.

`orbit workspace sync` rewrites old names in managed and workspace-local
definitions; `orbit workspace sync --check` lists pending rewrites as
`migrated`. Sync preserves a fork as written, so its old names wait for the
next mint, scheduler tick or dispatch. A rewrite changes only list items,
keeping comments and the managed or forked state.

Each rewrite is logged to `tool-name-migrations.jsonl` under `.orbit/state/` (plugin
rewrites to `~/.orbit/state/`), and a task gets a `tool_names_migrated` history
entry.

Plugin rewrites preserve exact consent. Before changing a matching installed
manifest, Orbit durably retains its original bytes under
`~/.orbit/state/plugin-tool-name-originals/`, keyed by original SHA-256.

If the rewritten file lands but its digest record and rollback do not, a later
ordinary open verifies the retained original against the recorded digest and
accepts only its exact tool-name rewrite, including mixed legacy and canonical
names and repeated items. The loader snapshots before migration, so the next
open loads the repaired plugin.

For interrupted writes from older versions with no retained original, Orbit
tries the all-legacy spelling, then mixed spellings of up to ten convertible
list items while skipping comments. If list-shaped comments add convertible
items, it makes a second pass that includes them; the ten-item mixed-search
cutoff applies separately to each pass, and the comment-inclusive pass counts
list-shaped comment items. The all-legacy candidate is still tried when a
pass exceeds the cutoff.

Each pass evaluates at most 1,023 candidate spellings. Since the
comment-inclusive pass runs only when it adds comment items, both passes make at
most 1,534 evaluations (511 for nine items, then 1,023 for ten). Spellings from
the first pass may be evaluated again in the second, so evaluation and
distinct-string counts differ; there are at most 1,024 distinct strings overall.

An inclusive pass within the cutoff includes the first pass's candidates, while
one above the cutoff can add only its all-legacy candidate. Each candidate
preimage must hash to the recorded digest and replay to the exact on-disk bytes
with the current rewrite.

For historical comment-list rewrites, the former scanner must reproduce those
bytes and its parsed YAML document must equal the current rewrite's parsed
document. Larger ambiguous old lists need the reviewed plugin reinstalled with
`orbit plugin add --force` and enabled with the intended grants.

An unrelated manifest edit never gains consent through recovery. The plugin
migration has its own versioned completion marker, so installs the older pass
marked complete get this repair once.

The dashboard's **Automation › Auto-tasks** row has an **edit** link on the
trigger that changes only the schedule (cron, a fixed interval or
`deliveries_landed`). It runs the schedule half of `update` with the same
validation and refuses the save if the schedule changed since the page read it.
Every other field is read-only there.
