# Maintenance: retired keys and cleanup verification

## Contents

- [Retired compatibility keys](#retired-compatibility-keys)
- [Deprecated `workflow.agent_corpus`](#deprecated-workflowagent_corpus)
- [Verify the cleanup](#verify-the-cleanup)

## Retired compatibility keys

`machine.worker_containment_strict` remains deprecated and translated on load
with a deprecation warning (`true` → `"strict"`, `false` → `"warn"` when
`machine.worker_containment` is unset; explicit string modes win; non-booleans
fail closed). `orbit config get`/`set` refuse it, and
`orbit doctor --fix-retired-config-keys` refuses blind deletion of `true` unless
`machine.worker_containment = "strict"` is set in the same file.

These keys are removed and ignored with a warning. `orbit config get`/`set` refuse
them with a note naming the fixed value, and
`orbit doctor --fix-retired-config-keys` deletes them:

- `machine.github_quota.*`, `machine.script_timeout_max_seconds`,
  `machine.script_scratch_max_bytes`
- `workflow.ci_infrastructure_retry.{max_attempts,backoff_seconds}`,
  `workflow.ci_sweep_resolution_runs`, `workflow.final_recovery_wait_hours`
- `decision_channel.notice_after`, `pr.publish_held_task_text`
- `workflow.lock_modes`: the repair first moves `shared` patterns that name exact
  paths to `workflow.unlocked_context_paths`. For any other table it changes no
  file and says why; list the paths there by hand and delete the table. Until
  then those paths lock, so fewer tasks run in parallel
- `tasks.id_start`: has no fixed value. The repair first saves the floor in the
  task registry, and changes no config file if it cannot. Run it on every host
  that sets the key: until then new tasks there may take lower numbers.
  `orbit init --task-id-start <N>` sets a new floor.

All other earlier compatibility shims have been purged.

These settings are **not** removed automatically as ordinary unknown keys; a
same-file preflight refuses load and/or repair until you migrate them:

- Boolean `machine.worker_containment` (`true`/`false`): refused by both config
  load and `orbit doctor --fix-retired-config-keys`; set `"off"`, `"warn"`, or
  `"strict"` explicitly in that file (if `false` conflicts with
  `machine.worker_containment_strict = true`, resolve the conflict explicitly
  then remove `machine.worker_containment_strict`).
- `machine.worker_containment_strict = true`: still translated on load with a
  deprecation warning, but `orbit doctor --fix-retired-config-keys` refuses
  blind deletion unless `machine.worker_containment = "strict"` is explicitly
  set in the same file.
- Enabled retired review gates: `operation.review_policy = "before-pr"` (or
  `"before_pr"`) and `review.before_pr = true` refuse both load and repair
  until the same file sets `review.timing = "before_landing"` (recommended) or
  `"before_pr"`. `review.before_landing = true` refuses both load and repair
  until the same file sets `review.timing = "before_landing"` (only
  `before_landing` is accepted).
- `operation.review_policy = "after-landing"`: warns as unknown on load and
  does not enable `delivery-code-review`, but
  `orbit doctor --fix-retired-config-keys` refuses automatic removal until you
  migrate it manually per
  [Diagnose and repair](maintenance-diagnose.md#diagnose-and-repair) first.

By contrast, `review.timing` remains supported (`off`, `before_landing`, and
deprecated `before_pr` with a bounded warning; older spellings `none`,
`after_landing`, `after-landing`, `before-pr`, and `before-landing` still
parse on load).

The retired backend environment override is removed, and naming `agent-invoke`
in `machine.mcp.toolsets` or `--toolset` is now refused.

These remaining purged keys are ordinary unknown settings that warn and are
ignored on load, and `orbit doctor --fix-retired-config-keys` removes them
(backing up edited files first):

- Disabled or other values of `operation.review_policy` (such as `"none"`),
  `review.before_pr = false`, `review.before_landing = false`
- `operation.review_minutes`, `operation.review_crew`
- `workflow.system_crew`, `workflow.final_recovery_crews`,
  `workflow.purpose_crews.{ci_failure_sweep,dependabot,merged_head_repair}`
- `[consensus]`, `[runtime]` (incl. `runtime.backend`), empty `[operation]`,
  and inert `crews.*.backend = "cli"`

### Deprecated `workflow.agent_corpus`

`[workflow.agent_corpus]` is now an ordinary unknown table: config load warns
and ignores it, and `orbit doctor --fix-retired-config-keys` removes it. It no
longer supplies a pilot corpus mapping, injects corpus guidance, appends corpus
entries, or supports `orbit decision consolidate`.

Two groups outside the tables need their own step:

- **Unknown keys and tables** (anything the registry does not know, including
  typos and leftover `[routines]`, `[runtime]`, or `[operation]` tables) are
  reported with a did-you-mean hint where possible. The repair removes them
  too, so read the list first when a newer Orbit binary shares the file.
- **A legacy `after-landing` review policy** is never removed automatically;
  migrate it per [Diagnose and repair](maintenance-diagnose.md#diagnose-and-repair).

## Verify the cleanup

1. List what still sets a retired or unknown key, and where (global and
   workspace `config.toml`):

   ```bash
   orbit doctor --check retired-config-keys
   orbit doctor --all           # lists every retired and unknown key
   ```

   `--check` prints only the first key found; use `--all` when several are set.

2. Remove leftover keys in one pass. The repair backs up each edited
   `config.toml` and writes nothing on a second run. Delete `agent-invoke` from
   `machine.mcp.toolsets` and any `--toolset` argument by hand.

   ```bash
   orbit doctor --fix-retired-config-keys
   ```

3. Confirm the load is clean and the removed commands are gone:

   ```bash
   orbit doctor                 # no retired-config-keys finding should appear
   orbit config show --all      # loads with no deprecation or unknown-key warning
   orbit agent --help           # `ladder` is not listed
   orbit visual                 # reports an unrecognized subcommand
   ```
