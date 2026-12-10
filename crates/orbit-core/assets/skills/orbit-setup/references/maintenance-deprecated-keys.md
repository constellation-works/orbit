# Maintenance: deprecated keys and cleanup verification

## Contents

- [Deprecated keys: translated, ignored or fixed](#deprecated-keys-translated-ignored-or-fixed)
- [Deprecated `workflow.agent_corpus`](#deprecated-workflowagent_corpus)
- [Verify the cleanup](#verify-the-cleanup)

## Deprecated keys: translated, ignored or fixed

These keys still load, warn on every load, and are refused by `orbit config get`
and `set` (except `machine.worker_containment`, which stays settable; only its
boolean form is deprecated). `orbit doctor --problems` names each with the file
that sets it; `orbit doctor --fix-retired-config-keys` acts as the tables say.
Past its recognized date a key becomes an unknown setting, reported by the same
`retired-config-keys` check. A row with no date means the load warning gives none.

**Translated** keys are rewritten into their replacement in the same file, then
removed. The replacement is written only when that file does not already set it,
so an explicit modern value wins. Exception: `machine.worker_containment`'s
boolean value is rewritten in place and the key kept.

| Key | Becomes | Recognized until |
|---|---|---|
| `operation.review_policy` | `before-pr` sets `review.timing = "before_pr"` (deprecated but works; prefer `before_landing` or `off`). `after-landing` and `none` turn neither review on; after-landing review is the `delivery-code-review` auto-task's flag: `orbit auto-task toggle delivery-code-review on` or `off`. A `[review]` table in the same file wins. | None stated |
| `operation.review_minutes` | `review.minutes`, now one candidate's limit, not a lineage total | None stated |
| `operation.review_crew` | `workflow.purpose_crews.review`, same crew or pool | None stated |
| `workflow.final_recovery_crews` | `workflow.purpose_crews.final_recovery`, same pool | None stated |
| `workflow.purpose_crews.ci_failure_sweep`, `dependabot`, `merged_head_repair` | `workflow.purpose_crews.sweep_tasks`, the one pool for all sweep-filed tasks. Load fails if one file sets them to different pools. | None stated |
| `review.before_pr`, `review.before_landing` | `review.timing`: `before_pr`, `before_landing` or `off`. Both `true` fails load. | None stated |
| `machine.worker_containment` as `true` or `false`, with `machine.worker_containment_strict` absent | `"warn"` or `"off"` (in place; key stays settable) | None stated |
| `machine.worker_containment_strict` | `machine.worker_containment = "strict"` when `true`; `false` keeps the boolean's mode. Refused beside a `false` boolean. | None stated |
| `workflow.crew_performance_types` | `workflow.task_types`, same ordered entries | 2026-12-07 |

**Ignored** keys have no value to set. Delete them.

| Key | What to do instead | Recognized until |
|---|---|---|
| `crew_memory.enabled` | Remove the ignored key. | At least 2026-12-22 08:00 UTC |
| `workflow.system_crew` | Nothing; system work draws from the `workflow.<tier>_complexity_crews` pools. | None stated |
| `execution.env.inherit` | Nothing; inheritance is fixed off. Doctor reports it as an unknown setting with a did-you-mean hint. | None (unknown setting) |

### Deprecated `workflow.agent_corpus`

The `[workflow.agent_corpus]` table still loads with a deprecation warning on
each config load, and `orbit config get` and `set` refuse the key. The mapping
remains only for legacy workspace-local pilot audits that locate their issue
corpus through it. It no longer injects corpus guidance into activity prompts,
appends corpus entries automatically, or supports `orbit decision consolidate`;
those runtime features have no replacement.

If no legacy pilot audit still needs the mapping, remove the table from the
`config.toml` that sets it, or run `orbit doctor --fix-retired-config-keys`,
which backs up edited files and removes deprecated keys. Review `orbit doctor
--problems` first: the repair also removes other retired, deprecated or unknown
keys it reports.

Then check `orbit doctor --problems` for any remaining `workflow.agent_corpus`
entry and run `orbit config show --all` to confirm the config loads without that
key's deprecation warning.

Keys whose window has closed, such as the former fixed-bound tuning keys, the `[notice]`, `[attention]`, `[lease]` and `[assistance]` tables and the browser-session keys, are ordinary unknown settings. They warn as unknown, `orbit config get` and `set` report an unknown key, and `orbit doctor --fix-retired-config-keys` removes them.

Two groups outside the tables need their own step:

- **Unknown keys and tables** (anything the registry does not know, including
  typos and a `[routines]` table left from an older release) are reported as
  `unknown and ignored`, with a did-you-mean hint where possible. The repair
  removes them too, so read the list first when a newer Orbit binary shares the
  file.
- **A legacy `after-landing` review policy** is never removed automatically;
  migrate it per [Diagnose and repair](maintenance-diagnose.md#diagnose-and-repair).

## Verify the cleanup

1. List what still sets a retired key, and where (global and workspace
   `config.toml`):

   ```bash
   orbit doctor --check retired-config-keys
   orbit doctor --problems      # lists every retired, deprecated and unknown key
   ```

   `--check` prints only the first key found; use `--problems` when several are set.

2. Remove leftover keys in one pass. The repair backs up each edited
   `config.toml`, writes each translated replacement before removing the old key,
   and writes nothing on a second run. It refuses while a legacy `after-landing`
   review policy is set; migrate that first per [Diagnose and repair](maintenance-diagnose.md#diagnose-and-repair).

   It removes keys, not list entries: delete `agent-invoke` from
   `machine.mcp.toolsets` and any `--toolset` argument by hand.

   ```bash
   orbit doctor --fix-retired-config-keys
   ```

3. Confirm the load is clean and the removed commands are gone:

   ```bash
   orbit doctor --problems      # no retired-config-keys warning should appear
   orbit config show --all      # loads with no deprecation or unknown-key warning
   orbit agents --help          # `ladder` is not listed
   orbit visual                 # reports an unrecognized subcommand
   ```
