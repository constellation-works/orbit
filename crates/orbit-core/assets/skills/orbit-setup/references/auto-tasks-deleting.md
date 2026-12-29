# Auto-tasks: deleting a definition and plugin-seeded definitions

## Contents

- [Deleting a definition](#deleting-a-definition)
- [Definitions a plugin seeds](#definitions-a-plugin-seeds)

## Deleting a definition

`disable` pauses a definition and keeps it listed. `remove` deletes the YAML
file, its scheduler cursor and, for a `deliveries_landed` definition, its
consumer state. Every delete writes an audit record of who deleted what and the
optional `--reason`. A failed delete leaves the definition and cursor in place;
if it failed releasing a pinned ref, the consumer reset before it stays applied
as its own audited reset.

- It refuses while a task minted from the definition is open, naming those
  tasks. Finish or close them, or pass `--force`, which leaves them as they are.
- A delivery consumer is torn down through the audited `reset` (see [below](auto-tasks-delivery.md#what-reset-does))
  and every pinned `refs/orbit/automation/*` ref it held is deleted. So delete
  refuses whenever that reset would (an executing action, or a consumer owned
  by another machine) and points at `orbit auto-task reset <name>` to preview.
  `--force` abandons an executing action, as for `reset`.
- Deleting a shipped default [below](auto-tasks-catalog-reviews.md#the-18-seeded-definitions)
  records an opt-out in `.orbit-managed-assets.json` under `.orbit/auto_tasks/`.
  `orbit workspace init --force` and `orbit workspace sync` leave it absent and
  `orbit doctor` does not report it missing. Use this to drop the code sweeps
  from a repository with no code.
- `orbit auto-task restore <name>` brings back a deleted shipped default with
  the shipped content and `enabled` value (disabled for every default,
  including `host-health`) and clears the opt-out, so reseeds manage it again.
  It refuses a name Orbit does not ship and an existing definition.
  `auto-task add` under a deleted default's name creates your own definition;
  the opt-out stays, so reseeds never overwrite it.
- Under a deleted shipped review's name, `auto-task add` needs operator authority
  instead; restore the shipped definition with `orbit auto-task restore <name>`.
- To keep a workspace to a chosen set of shipped defaults, set
  `seeding.auto_tasks` (and `seeding.routines`) to `"none"` or a list of names
  rather than deleting one by one. Every seeding path, upgrades included,
  honours it; narrowing it retires left-out defaults Orbit seeded and you never
  edited, and preserves an edited one under `.orbit/.retired-managed/`.
  `restore` refuses a name the policy leaves out.

  Follow [Seeding policy](configuration-layers.md#seeding-policy) to change an
  existing workspace's policy, preview sync and verify.
  `orbit workspace init --preset <file>` applies a policy, plugin-seeded
  enables and config keys from one reviewed file; the
  [configuration reference](https://orbit-cli.com/reference/config/#workspace-presets)
  has its format.

A user-authored definition records no opt-out; delete just removes it.
`remove` and `restore` are not on MCP; there (with `--toolset automation`),
disable the definition, or use `orbit auto-task disable <name>`.

Required tools in a template extend an allowlist activity's baseline; in a
deny-list activity they cannot override `tool_disallow_list`. `agent_implement`
refuses to start when the list covers one.

`final_recovery`, `step_failure_recovery`, `pr_conflict_recovery`,
`agent_review_repair`, `review_reconciliation_review`, `task_pilot`,
`resident_cycle` and `triage_escalation` drop that
requirement from the requested tools and record a note; the tool stays
uncallable. Other activities keep the refusal. Required tools never replace the
list or bypass runtime capability, policy, filesystem, subprocess or
authentication checks.

Invalid, inactive, wildcard or non-agent-facing names fail dispatch before the
provider starts.

The shipped `delivery-code-review` and `friction-curation` defaults require
`orbit.task.update` to persist their report or maintain task relations;
`friction-curation` also requires `orbit.friction` action `update`, never the
operator-only `orbit.friction.resolve`. These can hold follower placement,
since task updates are denied in claimed mode and friction updates are outside
the closed claimed-owner bridge. Required-tool metadata grants no authority
over either restriction.

`qa-sweep` keeps its claimed path: it requires `orbit.task.add`,
`orbit.task.artifact` action `put` and `orbit.task.show`, and persists the
execution summary with `orbit.task.update` only on the owner (a claimed worker
returns it for owner import), so it does not unconditionally require that tool.

`path-risk-review` does the same for its creation-grant reauthorization: it runs
the step when `orbit.task.update` is available and otherwise leaves the filed
task held for the pilot, so it declares no grant and its placement is unchanged.

Worked example: a template declaring exactly `github.auth.status`,
`github.run.list`, `github.run.view`, `github.run.logs` and `github.pr.list`
runs minted instances under
`effective_tools = activity baseline ∪ those five names` in allowlist mode. The
shipped deny-list `agent_implement` already includes those GitHub reads; tasks
requesting nothing keep that baseline.

Inclusion is only tool membership: `github.auth.status` may still report
`available: false` or `authenticated: false` when the lane has no GitHub CLI or
credentials. That is unavailable evidence, not a clean CI result.

## Definitions a plugin seeds

`orbit plugin enable <ns>` seeds each plugin-shipped definition as
`.orbit/auto_tasks/<ns>-<name>.yaml` with `enabled: false` and a
`# provenance: plugin:<ns>@<version>` header; a plugin may not ship an enabled
definition. Review it, then `orbit auto-task enable <ns>-<name>`.

An upgrade re-seeds a file only while it matches what the plugin wrote; an
edited file is preserved with a warning until `orbit plugin enable <ns>
--force`. While the plugin is disabled, removed or switched off in this
workspace, the definition stays on disk, is skipped and hidden from listings:
`orbit auto-task list --all` shows it `inactive` with a reason naming the
plugin, and `orbit auto-task show <name>` still resolves it.

Minted tasks carry `plugin:<ns>` beside `auto-task:<name>`, so provenance
survives the plugin's removal.
