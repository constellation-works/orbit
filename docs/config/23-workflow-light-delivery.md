---
type: context
summary: "How to skip review or validation for light changes, classify landed lines as code, tests or other, exclude non-reviewable paths, and assign regression fix layers."
reader: "an operator configuring light-delivery exemptions, diff line classification, and regression fix layers"
question: "how do I skip review or validation for light changes and classify landed lines?"
created_date: 2026-12-10
---

# Light delivery and diff classification

Skip review or local validation for light changes with `workflow.light_delivery_paths` and `workflow.review_skip_tags`, classify landed lines with `workflow.test_paths`, `workflow.non_code_paths`, and `workflow.non_reviewable_paths`, and group regression fixes by path with `workflow.regression_layers`.

A candidate is the proposed tree a task's run produces before delivery; see [Workflow configuration](03-workflow.md#terms-on-this-page) for other workflow terms.

**On this page**

- [Skip review or validation for light changes](#skip-review-or-validation-for-light-changes)
- [Count landed lines as code, tests or other](#count-landed-lines-as-code-tests-or-other)
- [Give regression fixes a layer](#give-regression-fixes-a-layer)

## Skip review or validation for light changes

| Key | Default | What it does |
|---|---|---|
| `workflow.light_delivery_paths` | see [defaults](#light-delivery-path-defaults) | Path globs a candidate must change only within for a `skip-review` or `skip-validation` task to skip agent review or local validation. A leading `!` excludes. `[]` disables both tags. |
| `workflow.review_skip_tags.<tag>.paths` | unset | Path globs a candidate carrying `<tag>` must change only within to skip agent review. Same syntax; `["**"]` is allowed. |
| `workflow.review_skip_tags.<tag>.guard` | unset | Optional repository-relative executable that must exit 0 for `<tag>` to skip agent review. |

See [light delivery](04-workflow-tags.md#light-delivery-skip-review-and-skip-validation) and [review-skip tags](04-workflow-tags.md#review-skip-tags-workflowreview_skip_tags).

The guard is read from the delivery's base revision. It receives the base and head as its first two arguments.

### Light delivery path defaults

```toml
[workflow]
light_delivery_paths = [
  "docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**",
  "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py",
]
```

<a id="landed-diff-classification"></a>

## Count landed lines as code, tests or other

Each landed delivery records the lines it added and deleted, and the files it changed. They go in three classes for Analytics › Metrics › Lines changed.

| Key | Default | What it does |
|---|---|---|
| `workflow.test_paths` | see [defaults](#classification-defaults) | **Advanced.** Path globs whose changed lines count as tests. |
| `workflow.non_code_paths` | see [defaults](#classification-defaults) | **Advanced.** Path globs whose changed lines count as other: docs, config, data and assets. |
| `workflow.non_reviewable_paths` | `[]` | **Advanced.** Path globs left out of the reviewable-lines denominator. |

### How a path gets its class

A changed path that matches `workflow.test_paths` counts as tests. Otherwise one that matches `workflow.non_code_paths` counts as other. Anything else counts as code.

Both lists use the `workflow.light_delivery_paths` glob syntax. `*` matches within a component, `**` across components, and a leading `!` excludes. A list with no positive glob matches nothing.

The defaults are language-neutral naming conventions. Set them to your repository's layout.

```toml
[workflow]
test_paths = ["**/tests/**", "e2e/**"]
non_code_paths = ["docs/**", "**/*.md", "website/**"]
```

A rename counts its changed lines only. A binary file counts as a changed file with no lines. A change to either list applies to deliveries recorded after it. Rows already recorded keep their classes.

### Classification defaults

- `workflow.test_paths` matches test directories and `*_test.*`, `*.test.*`, `test_*.*`, `*_spec.*` and `*.spec.*` files.
- `workflow.non_code_paths` matches docs, Markdown, data, lock files, goldens and images.

```toml
[workflow]
test_paths = [
  "**/test/**", "**/tests/**", "**/__tests__/**", "**/spec/**", "**/testdata/**",
  "**/*_test.*", "**/*.test.*", "**/test_*.*", "**/*_spec.*", "**/*.spec.*",
]
non_code_paths = [
  "docs/**", "**/*.md", "**/*.mdx", "**/*.rst", "**/*.txt", "**/*.json",
  "**/*.yaml", "**/*.yml", "**/*.toml", "**/*.lock", "**/*.csv", "**/*.golden",
  "**/*.png", "**/*.jpg", "**/*.jpeg", "**/*.gif", "**/*.webp", "**/*.svg",
  "**/*.ico", "**/LICENSE*",
]
```

### Leave lines out of the reviewable count

`workflow.non_reviewable_paths` is a separate exclusion, for the reviewable-lines denominator used by the per-line experiment metrics, `cost_per_line` and `lead_time_per_line`. It uses the same glob syntax.

```toml
[workflow]
non_reviewable_paths = ["**/*.golden", "**/*.lock", "**/generated/**"]
```

- Docs and config stay reviewable. List lockfiles, goldens, snapshots and generated files here.
- This list is not `non_code_paths`, and it is not a built-in toolchain list. Unset and `[]` exclude nothing.
- A pure rename, a path move with no edited lines, is also left out.
- Each task's count is taken from that task's own commits.
- A row recorded before the denominator existed, or whose commits cannot be isolated to that task, keeps an unavailable denominator. Re-diffing a shared landing range never fills it in.
- A change to the list applies only to deliveries recorded after it.

<a id="regression-layers"></a>

## Give regression fixes a layer

`orbit codebase analytics` and `show`, and the dashboard's Codebase view, give each `regression_from` link a layer. The layer is where the regression task's fix sits.

| Key | Default | What it does |
|---|---|---|
| `workflow.regression_layers` | `ci_tests` and `docs_skills` rows | **Advanced.** Ordered `[[workflow.regression_layers]]` tables, each a `name` plus `prefixes`, `dirs` and `suffixes` path rules. |

### How a fix gets its layer

A fix's landed paths, else its declared footprint, map through `workflow.regression_layers`. A path is in the first row with a matching rule.

- It starts with one of the row's `prefixes`.
- One of its directory components equals one of the row's `dirs`.
- It ends with one of the row's `suffixes`.

A path no row matches is `other`. A fix with no path is `unknown`.

The fix takes the layer most of its paths map to. Ties go to the earlier row. `ci_tests` and `docs_skills` count only when the fix touched nothing else.

Breakdowns list the layers in row order, then `other` and `unknown`. `--layer`, the tool's `layer`, accepts exactly those names.

### Set your own layers

Unset, the list holds two repository-neutral rows. Setting it replaces them, so repeat them if you want them.

```toml
[[workflow.regression_layers]]
name = "ci_tests"
prefixes = [".github/"]
dirs = ["tests", "testdata", "fixtures"]

[[workflow.regression_layers]]
name = "docs_skills"
prefixes = ["docs/"]
suffixes = [".md"]

[[workflow.regression_layers]]
name = "web"
prefixes = ["web/", "packages/ui/"]
```

- Each row needs a unique `name` other than `other` and `unknown`, and at least one rule.
- Each `dirs` entry is a single path component.
- A refused list is a load error that names the key.
- `[]` puts every path in `other`.
- Layers are computed when the analytics scan runs, so a changed list applies to the next scan.
