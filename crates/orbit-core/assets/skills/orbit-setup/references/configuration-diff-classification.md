# Configuration: landed diff classification

## Contents

- [Landed diff classification](#landed-diff-classification)

## Landed diff classification

Each landed delivery records lines added and deleted and files changed in
three classes, shown under Analytics › Metrics › Lines changed. Each changed
path is classed in order:

1. Matching `workflow.test_paths`: **tests**.
2. Otherwise matching `workflow.non_code_paths`: **other**.
3. Anything else: **code**.

Both keys are glob arrays with `workflow.light_delivery_paths` syntax: `*`
stays within one component, `**` spans components, a leading `!` excludes. A
path passes a list when some positive glob matches and no `!` glob does,
regardless of order; a list with no positive glob (`[]`) matches nothing. A
`!` glob removes a path from its own list only, so it falls through: `!**/fixtures/**`
in `test_paths` makes fixtures other or code, per `non_code_paths`.

Unset defaults (language-neutral):

- `workflow.test_paths`: `test/`, `tests/`, `__tests__/`, `spec/` and
  `testdata/` directories at any depth, and files named `*_test.*`, `*.test.*`,
  `test_*.*`, `*_spec.*` or `*.spec.*`.
- `workflow.non_code_paths`: `docs/**`, and prose, data, configuration, lock,
  golden, image and `LICENSE*` files at any depth (e.g. `*.md`, `*.rst`,
  `*.json`, `*.toml`, `*.lock`, `*.png`).
- `workflow.non_reviewable_paths`: empty. These paths leave the
  reviewable-lines denominator. It is not the non-code class (docs and config
  stay reviewable) nor a built-in generated-file list; set lockfiles, goldens,
  snapshots and generated paths when their lines should not count.

Set a key only when the layout differs. An array replaces the inherited value
wholesale, so copy any default you still want. Use the workspace file for one
repository, `--global` for every repository on the host:

```toml
[workflow]
test_paths = ["**/tests/**", "e2e/**", "**/*_test.*"]
non_code_paths = ["docs/**", "**/*.md", "assets/**"]
```

```bash
orbit config set workflow.test_paths '["**/tests/**", "e2e/**"]'
```

A rename counts only its changed lines; a binary file counts as one changed
file with no lines.

**Inspect the effective lists.** `orbit config keys --json` confirms both keys
(`array<string>`, section `delivery`).

`orbit config get workflow.test_paths` prints the effective value, default
included; `orbit config show --all` labels configured values by source
(`workspace`, `global`, or `environment`; `workflow.default_crew` shows
`environment` when `CONSTELLATION_DEFAULT_PROVIDER` supplies it, since no
provider detection runs at config load).

Compiled-in defaults show `default`; keys with neither a value nor a default
show `unset`. File paths appear in the `Layers (later wins)` banner or `--json`
per-key provenance.

**Verify a change on a new delivery.** The lists compile when a runtime opens
the workspace, so first restart long-running processes such as
`orbit web serve` and any active drain. Note the window's Lines changed
totals, let a delivery land whose files span the classes, and compare.
Metrics aggregate by bucket, so expect the change in the landing bucket, not a
row per delivery. Do not edit recorded rows to test it.

**Changes do not reclassify history.** A list change applies only to
deliveries recorded after it; existing rows keep their classes.

**Reviewable lines are recorded forward only.** A landed row also stores the
reviewable lines of the task's own commits: added and deleted, minus pure
renames and `workflow.non_reviewable_paths`. Rows written before that
denominator existed, or whose commits cannot be isolated to the one task, stay
unavailable; nothing re-diffs a shared landing range.

`cost_per_line` and `lead_time_per_line` leave both kinds out and count them
separately per arm. A `workflow.non_reviewable_paths` change applies only to
later deliveries.

**Backfill is not a policy change.** `orbit migrate --backfill-diff-stats
[--limit N]` applies pending migrations, then records rows only for done tasks
that landed before diff stats existed and have no row. It classifies with the
lists in effect when it runs, so set them first.

It records reviewable lines only when the landing's commits isolate to that
task; otherwise the denominator is unavailable. It never rewrites existing rows.
Run `orbit migrate` without flags to see pending migrations first.
