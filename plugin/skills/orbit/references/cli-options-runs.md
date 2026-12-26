# CLI option details: runs and automation

What an option does beyond its one line of help. Each entry names the subcommand, then the option. An option that is
not here has nothing to add to `orbit <command> --help`, which also lists the accepted values.

## Contents

- [`orbit agents`](#orbit-agents)
- [`orbit audit`](#orbit-audit)
- [`orbit auto-task`](#orbit-auto-task)
- [`orbit automation`](#orbit-automation)
- [`orbit clock`](#orbit-clock)
- [`orbit codebase`](#orbit-codebase)
- [`orbit gc`](#orbit-gc)
- [`orbit job`](#orbit-job)
- [`orbit log`](#orbit-log)
- [`orbit resident`](#orbit-resident)
- [`orbit routine`](#orbit-routine)
- [`orbit run`](#orbit-run)
- [`orbit script`](#orbit-script)

## `orbit agents`

- `scorecard --window <WINDOW>`: Count work in this period, or over the newest delivery attempts. Also on `orbit
  agents show`.
- `scorecard --execution <EXECUTION>`: Which implementer tasks to count: managed, all or interactive. Also on `orbit
  agents show`.
- `show --effort <EFFORT>`: The row's recorded effort; optional when the crew and model name one row.

## `orbit audit`

- `export --format <FORMAT>`: Export file format. Explicitly selecting `json` also uses JSON for the confirmation.
- `list --workspace-id <WORKSPACE_ID>`: Filter by trusted stored workspace ID (not a registered name or path).
- `list --reported`: List agents' reports of calls that ran inside their runs, instead of events. Orbit keeps these
  reports apart from the audit events it records itself.

## `orbit auto-task`

- `add --deliveries-landed <DELIVERIES_LANDED>`: Delivery trigger JSON: branch, threshold, max_wait_minutes, coverage
  (landed_code_review_v1|scoped_security_review_v1). Optional: owner_machine (default: the workspace's owner machine),
  max_items, retries, security_policy (boundaries and low_risk_paths globs that extend the built-in path rules;
  accepted with either coverage, but landed_code_review_v1 then also needs security evidence per batch). Also on
  `orbit auto-task update`.
- `add --tag <TAGS>`: Tag applied to each minted task (in addition to the provenance tag). Repeat.
- `add --granted-tools <GRANTED_TOOLS>`: Exact canonical tool names an operator grants every minted task's
  implementing activity (operator only).
- `delete --force`: Delete even while a minted task is open or a delivery action is executing. The open tasks stay as
  they are.
- `list --include-inactive-plugins`: Also list definitions seeded by a plugin that is switched off. Covers a plugin
  switched off in this workspace or on the host; each is marked inactive with the reason.
- `recover --adopt-settings`: Adopt the definition's current settings, retaining every pending, unresolved and
  accepted fact. Refused when the repository, branch, owner, coverage class or security policy changed, or while an
  action is executing.
- `recover --reissue-action`: Reissue the settled action that closed without accepted evidence, as a new task. The new
  task covers the existing frozen obligations. The closed task is left exactly as it settled.
- `recover --replay-history`: Prove and reconcile a content-preserving branch rebase. Without `--reason` this only
  previews the mapping and added obligations.
- `recover --reason <REASON>`: Operator explanation, retained in the recovery audit record. Required for settings
  adoption, action reissue, or history-replay apply.
- `reset --reason <REASON>`: Operator explanation, retained in the audit record. Required to apply; without it the
  command previews and writes nothing.
- `reset --force`: Reset even while an action is executing. The admitted task or run is abandoned, not cancelled.
- `toggle --dry-run`: With `on` for a condition definition: show what enabling would do, without enabling it. Shows
  what it would baseline or fire, and whether max_matches refuses it.
- `update --description <DESCRIPTION>`: New description of this definition, not of its minted tasks (those take
  `--body`).
- `update --required-tools <REQUIRED_TOOLS>`: Replacement exact canonical tools copied to minted tasks (empty clears).

## `orbit automation`

- `explain <DEFINITION>`: Routine or auto-task name, or job:<name> for a job's auto-task steps. Use routine:<name> or
  auto-task:<name> when both exist.

## `orbit clock`

- `tick --dry-run`: Report what would fire without dispatching or minting it. Still persists checkout validation and
  opens the scheduler store.

## `orbit codebase`

- `analytics --nature <NATURE>`: Count only regressions of this nature (absent: no classification). Also on `orbit
  codebase show`.
- `analytics --escape <ESCAPE>`: Count only regressions that escaped this way (absent: no classification). Also on
  `orbit codebase show`.
- `analytics --layer <LAYER>`: Count only regressions whose fix sits in this layer (a workflow.regression_layers name,
  other or unknown). Also on `orbit codebase show`.

## `orbit gc`

- `audit --older-than-days <DAYS>`: Retention window in days, overriding `retention.audit_days` (default 60).
- `runs --older-than-days <DAYS>`: Retention window in days, overriding `retention.runs_days` (default 30, minimum
  30).
- `worktrees --estimate-bytes`: Walk eligible worktrees to estimate reclaimable bytes. Dry-run skips this walk by
  default; `--confirm` always measures before removal.
- `worktrees --reclaim`: Reclaim `worktree.reclaim` paths and keep the checkout. Reports bytes per pattern for
  terminal runs with no live or undecidable worker; combine with --confirm to delete. --target-only is an alias.

## `orbit job`

- `resume --wait`: Wait for a terminal run state, up to 3600 seconds by default. Exit nonzero on wait expiry or an
  unsuccessful run; expiry reports wait_timeout=true with the actual run state and leaves the run active. Also on
  `orbit job run`, `orbit run job`, `orbit run task-pilot`.
- `run --input <INPUT>`: Input key=value pairs passed to all job steps (repeatable). Example: --input task_id=T123
  --input base=main. Also on `orbit run job`.
- `run --binding <NAME>`: Issue a global run binding that permits operator dispatch (operator terminal only). Also on
  `orbit run job`.

## `orbit log`

- `tail --target <TARGET>`: Filter by tracing target prefix (e.g. `--target orbit.policy` matches
  `orbit.policy.deny`).
- `tail --level <LEVEL>`: Filter by minimum log level. `error > warn > info > debug > trace`.
- `tail --path <PATH>`: Override the JSONL path (default: `$ORBIT_LOG_PATH`, then the host log). The host log is
  `$HOME/.orbit/state/logs/orbit.jsonl`. Provided primarily for tests.

## `orbit resident`

- `grant --add <ADD>`: Right to add, repeatable. One of dispatch, promote, merge, plugin_upgrade, refresh, recover,
  promote_held, answer_triage, jobs, config, auto_task, accept_shortfall, archive_superseded.

## `orbit routine`

- `list --include-inactive-plugins`: Also list routines seeded by a plugin that is switched off. Covers a plugin
  switched off in the routine's workspace or on the host; each is marked inactive with the reason.

## `orbit run`

- `auto --auto-concurrency <MODE>`: Forecast admission mode (default: `machine.auto_concurrency.mode`).
- `auto --review <LAYER>`: Add a review layer before landing when workspace policy has none. `before-landing` is
  recommended; `before-pr` is deprecated but still holds PR creation for a reviewer.
- `auto --low-complexity-crews [<CREW>...]`: Crew pool for unassigned low-complexity tasks (`crew` or `crew:weight`).
- `auto --medium-complexity-crews [<CREW>...]`: Crew pool for unassigned medium-complexity tasks (`crew` or
  `crew:weight`).
- `auto --hard-complexity-crews [<CREW>...]`: Crew pool for unassigned hard-complexity tasks (`crew` or
  `crew:weight`).
- `auto --xhard-complexity-crews [<CREW>...]`: Crew pool for unassigned xhard-complexity tasks (`crew` or
  `crew:weight`).
- `cancel --force`: Do not wait for a drain's in-flight leaves: stop them too, returning a pull drain's claims to the
  owner's backlog.
- `concurrency --claim-token <CLAIM_TOKEN>`: Token for this workspace's exclusive claim, when another operator holds
  one. Falls back to `ORBIT_WORKSPACE_CLAIM_TOKEN`. Also on `orbit run extend`, `orbit run ship`.
- `concurrency --set <N>`: New admission ceiling. Pull drains apply bounded before-landing review credit.
- `events -s, --step <STEP_ID>`: Filter to an activity step.id from the v2 job YAML, or its zero-based audit step
  index.
- `events --no-reconcile`: Report stored run records as-is, skipping stale-run reconciliation. Reconciliation
  finalizes an orphaned pending or running run as interrupted, releases its task reservations, and settles with their
  owner the pull claims an ended drain or leaf left. Also on `orbit run history`, `orbit run logs`, `orbit run show`.
- `history --state <STATE>`: Filter to comma-separated run states. States: pending, running, success, failed, timeout,
  skipped, retrying, cancelled, interrupted, held.
- `history --since <SINCE>`: Only runs created at or after this RFC 3339 time or relative duration (24h, 7d).
- `profiles --since <TIMESTAMP>`: Include forecasts at or after this RFC3339 timestamp; without --last, every one of
  them (accuracy only).
- `readiness --concurrency <N>`: Leaf-run concurrency to evaluate. Omit for the live local drain's ceiling, else a
  live pull drain's, else 5.
- `readiness --allow-crew <CREW>`: Evaluate as if the drain were restricted to these configured crews. Repeatable and
  comma-separated. Omitted, the live drain's own crew restriction applies (none when no drain is live or it has none).
- `settlements --since <SINCE>`: Only settlements recorded at or after this RFC 3339 time or relative duration (7d,
  24h). Also on `orbit run settlements-hydrate`.
- `settlements-hydrate --follower-workspace <WORKSPACE>`: The workspace on each follower where its leaves ran, by name
  or `ws_*` id as that host lists it.
- `ship -m, --mode <MODE>`: Pipeline mode. Explicit selections ship as singletons (default: registry `ship_mode`, else
  `pr`).
- `ship -b, --base <BASE>`: Base branch for shipment (default: registered workspace base branch, else `[workflow]
  base_branch`, else `main`).
- `ship --complete`: Authorize this run to finish delivery and move shipped tasks to `done`. Without it, shipped tasks
  go to `review`. Default off; never approves `proposed` work.
- `ship --allow-crew <CREW>`: Restrict an explicit shipment to these configured crews (repeatable, comma-separated).
- `ship --review <LAYER>`: Add a review layer to this run when workspace policy applies none. Only adds review.
  `before-landing` is recommended; `before-pr` is deprecated but still holds PR creation for a reviewer.
- `ship --ignore-dependency-delivery`: Skip the dependency-delivery check for the named tasks. Use it when a done
  dependency's work reached the base under a commit message that carries no `[ORB-…]` marker, so the setup refuses it
  as undelivered.
- `ship --strict-worker-containment`: Require a systemd user scope for this run and every worker it starts. Treats
  machine.worker_containment as strict for this invocation.
- `show --verbose`: Also list the catalog layer of every job and activity reference. By default only references that
  did not resolve to a shipped definition are listed.
- `task-pilot [TASK_ID]...`: Optional task IDs to audit (default: automatic discovery). Discovery finds
  proposed/backlog tasks with empty context_files or unassessed complexity.
- `task-pilot --base-branch <BRANCH>`: Base branch to inspect. Omit to use the registered workspace base branch, else
  `[workflow] base_branch`.

## `orbit script`

- `grant --output-max-files <COUNT>`: Most output files one step may keep, up to 64 (default 8). Each grant states it
  again; a re-grant without it returns to the default.
- `grant --output-max-file-bytes <BYTES>`: Largest output file one step may keep, in bytes (up to 64 MiB; default 1
  MiB). The maximum is 67108864 bytes and the default 1048576. A step's whole output set is also bounded by files
  times bytes and never exceeds 256 MiB.
- `grant --memory-max <SIZE>`: Memory ceiling of the script's own systemd scope, in bytes or K/M/G/T. Default: this
  host's `machine.worker_memory_max`. Never above the host's value; a re-grant without it returns to the default.
- `grant --tasks-max <COUNT>`: Process and thread ceiling of the script's own scope (default:
  `machine.worker_tasks_max`). Never above the host's value.
- `grant --cpu-quota <PERCENT>`: CPU ceiling of the script's own scope, as a percentage of one core. `200` = two
  cores; default: `machine.worker_cpu_quota`. Never above the host's value when that is set. Enforced only where
  systemd delegates the cpu controller.
