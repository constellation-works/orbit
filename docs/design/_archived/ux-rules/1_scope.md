---
title: "Scope: UX rules"
id: DS-53
owner: claude
created_date: 2026-10-29
updated_date: 2026-12-23
last_validated: 2026-11-05
status: Deprecated
feature: ux-rules
doc_role: scope
type: design
summary: "Scope: break the ux-review-ui and ux-review-cli prompts into named, executable rules (Playwright measurements for the dashboard and website, PTY captures for the CLI and MCP surface), run them on a routine, and file one open task per declared defect group or, without one, per failing rule and target, so the LLM reviews keep only the judgement work"
tags: [ux-rules, ui, cli, mcp, routines, auto-tasks, browser-kit]
---

# Scope: UX rules

Retired in [ORB-22844] (2026-11-07): the `ux-rules` routine was removed with its
`ux_rules_pipeline` job, the `prepare_rule_findings` and `file_rule_findings` activities, the
rule-findings filer and the `step.mjs` script adapter. Nothing runs the rules on a schedule or
files tasks from them, and no `ux_rules_runner` script grant is needed. `ux_rules.*` loads with
a deprecation warning and is ignored until 2026-12-07. `scripts/ux-rules/run.mjs` and the rules
stay as a hand-run QA and development tool: the QA full sweep's ux-measurement-browser scenario
and the dashboard visual-manifest coverage test use them. The text below is the record of the
design as it stood.

Status: phases 1-3 delivered the CLI runner in [ORB-19974], UI rules in
[ORB-19975], and the filer and disabled routine in [ORB-19976]. [ORB-20565]
subsequently shipped the script adapter and manifest template. Installation
requires an operator grant; the review-prompt handoff remains pending. The current `ux-review-ui` and
`ux-review-cli` definitions still carry their measurement sections. The scope
therefore remains building. Open question 1 is answered by [ORB-19985]: a
network-`none` script step cannot reach host loopback, so live-dashboard UI
measurement waits for script steps' network phase; CLI and fixture-mode UI
runs work. On 2026-10-29 the owner asked for a routine that runs periodic UI checks
against a list of rules, with the checks broken down into rules and their validation automated,
and the same for the CLI. The view manifest and capture settings it uses were originally defined by
the visual review design, now archived ([visual review](../visual-review/1_scope.md));
visual review was removed in [ORB-22807], and ux-rules keeps the manifest and capture driver.

Bearing: the design baseline was the CLI pass [ORB-19681] and UI pass
[ORB-19682]. The two auto-tasks in `ws_orbit` review the user-facing surfaces by hand, each every
4,320 minutes (three days), at `hard` complexity, tagged `no-diff-expected`:

- **`ux-review-ui`** walks the dashboard and the website at 1440px and 375px in every theme
  with the browser kit and files at most eight tasks per pass. Its prompt lists findings to
  measure ("compare sibling elements' `getBoundingClientRect()` tops and heights and their
  `getComputedStyle()` padding, gap, font-size and font-weight") and, since 2026-10-29,
  three appended regression sections: viewport containment of the document and the active
  pane, the Lifecycle diagnostics panel's body padding, and the backlog-forecast unavailable
  reasons.
- **`ux-review-cli`** walks the `orbit` CLI and the MCP tools in a scratch workspace and files
  at most eight tasks per pass. Its prompt measures help length with `wc -c`, compares `-h`
  with `--help`, and, since 2026-10-29, checks grouped-help alignment at 60, 80 and 120
  columns through a PTY, and diagnostic-summary spacing.

Both store a findings table as `ux-review.json` and compare it with the previous pass. The
browser kit pins one Playwright build per Orbit release
([browser checks](../../../development/browser-checks.md#browser-checks-on-a-prepared-host)). Jobs already
pair a collecting step with a deterministic filing step (`dependabot_alert_sweep_pipeline`:
`collect_dependabot_alerts` → `file_dependabot_alert_tasks`). [Script steps](../../script-steps/1_overview.md)
(phases 1-2 landed: a granted workspace script runs on Linux with no network) let a job run
a granted workspace script and read its JSON stdout.

## Problem

Most of what the two reviews check is a measurement, and an agent re-takes it by hand every
three days.

- **The prompts accrete.** Each reported regression becomes another dated paragraph of
  prose. The `ux-review-ui` prompt now spends more words on three specific regressions than
  on its general method, and every word is paid for on every pass.
- **Coverage varies by pass.** An agent with a 40-view surface, eight filing slots and a
  context budget measures some views carefully and others not at all. A regression fixed
  last week can return unnoticed because this pass skipped the view. Comparing with the
  previous pass's table helps only for views both passes looked at.
- **Measurements are not reproducible.** Two passes measure the same panel with different
  scripts, widths and data, so "still present" and "fixed" are judgements, not results.
- **Judgement is crowded out.** The work only a model can do (unclear copy, wasted space, a
  confusing flow) competes for the same context as `scrollWidth` arithmetic.
- **Cost.** A `hard` agent run every three days per surface, mostly doing what a script does
  in seconds.

The fact that shapes the fix: the measurements in both prompts are already concrete enough
to write as code (each names the property, the comparison and the threshold), and both
surfaces have deterministic drivers on every kit host: Playwright for the UI, a PTY for the
CLI.

## Goal

The two reviews' measurable checks become named rules in the repository, each a small
module that returns pass or fail per target with its measurements. A runner executes every
rule against every target it declares and writes one results file. A routine runs it and
files one open task per declared defect group or, without one, per failing rule and
target, deduplicated by a stable fingerprint, and comments on that task when the rule
passes again. The two auto-tasks then read the results instead of re-measuring, and keep
only the judgement findings. A newly reported regression becomes a new rule, not a new
prompt paragraph.

Unchanged: the delivery gate. Rules run on a schedule, outside the merge gate, so they add
nothing to it. They are not tests: the workspace adds tests only with bug fixes, and rules
are a separate, scheduled signal.

## Shape

### Rules

A rule is an ES module in the repository that exports its identity and a check:

```js
// scripts/ux-rules/ui/no-horizontal-overflow.mjs
export const rule = {
  id: "ui.no-horizontal-overflow",
  title: "No page or active-pane horizontal overflow",
  severity: "high",                       // shared scale: critical | high | medium | low | nit
  surface: "ui",                          // ui | cli
  targets: { views: "*", widths: [1440, 1166, 375] },
};

export async function check(ctx) {        // ctx.page: Playwright page at the target
  const m = await ctx.page.evaluate(() => {
    const d = document.documentElement;
    const pane = document.querySelector("[data-active-pane]") ?? d;
    return { doc: [d.scrollWidth, d.clientWidth], pane: [pane.scrollWidth, pane.clientWidth] };
  });
  const over = Math.max(m.doc[0] - m.doc[1], m.pane[0] - m.pane[1]);
  return over > 1
    ? ctx.fail({ measurements: m, excess_px: over, region: "viewport" })
    : ctx.pass({ measurements: m });
}
```

- **Surfaces.** `ui` rules receive a Playwright page already at the target view, width and
  theme. `cli` rules receive a runner that executes an argv in a scratch workspace and
  returns stdout, stderr, the exit code and, for PTY targets, the rendered screen at a
  verified width.
- **Targets.** UI targets are views from the view manifest
  (format originally defined in [visual review §3](../visual-review/2_design.md#3-the-view-manifest)) × widths × the
  view's themes and states. CLI targets are argv lists, or `"*"` for every command the
  binary lists, × widths for PTY rules.
- **Results.** `pass`, `fail` with measurements and evidence (a screenshot or a captured
  screen), `error` (the rule threw: a rule defect, never a product finding) or `skipped`
  with a reason.
- **Rules are reviewed like code.** They live in the repository, change through ordinary
  deliveries, and a rule that misfires is fixed or disabled in a diff with its reason.
- **Severity is the rule's.** A run never changes it; a rule whose severity is wrong is
  edited.

### First rule sets

Seeded from the two prompts. Each line is one rule.

| Surface | Rule | Measures |
|---|---|---|
| ui | `no-horizontal-overflow` | Document and active pane: `scrollWidth <= clientWidth + 1`; bounded table wrappers exempt. |
| ui | `panel-body-padding` | Every panel body has non-zero inset from its border and header divider, equal to its siblings'. |
| ui | `sibling-spacing` | Siblings of one documented semantic kind in one container share padding, font size and weight. The measured rule is in `scripts/ux-rules/README.md`. |
| ui | `control-size` | Buttons in one toolbar or row share height, padding, font size and weight. |
| ui | `aligned-starts` | Neighbouring columns' first content starts at the same top. |
| ui | `even-row-panels` | Panels side by side in one row have equal heights. |
| ui | `bounded-length` | Page `scrollHeight` at most N viewports, and lists past N rows paginated or capped. |
| ui | `nested-card` | No bordered or filled box directly inside a bordered panel without a grouping role or label, except a full-bleed unframed panel band with no margin (within 1px on every side). A full-width framed, separated or negatively offset card still counts. The measured rule is in `scripts/ux-rules/README.md`. |
| ui | `contrast` | Text at least 4.5:1 (3:1 for large text) against its effective background; text inside natively disabled controls is exempt (inactive components). |
| ui | `accessible-name` | Buttons, links, inputs and images have an accessible name. |
| ui | `console-clean` | No page errors, console errors or failed same-origin requests while rendering. |
| cli | `help-alignment` | In grouped help, sibling rows' descriptions start in one column with at least two spaces after the longest name, at 60, 80 and 120 columns through a PTY, and piped. |
| cli | `help-hanging-indent` | Wrapped descriptions keep one hanging indent and no hand-inserted line breaks. |
| cli | `short-help-shorter` | Wherever both exist, `-h` carries no content `--help` lacks: a word comparison without clap's help-flag footer, not a byte comparison, since clap's aligned short layout can have more bytes than the long one. A command whose `--help` adds no words is skipped as having no long help. |
| cli | `help-length` | Per-flag help is one line; long help within a byte budget per command. |
| cli | `json-valid` | `--json` output parses and keeps its top-level shape across two calls. |
| cli | `error-exit-codes` | Common mistakes (unknown id, bad flag, conflicting flags) exit non-zero with a next step in the message. |
| cli | `mcp-description-length` | MCP tool and field descriptions within a byte budget. |
| cli | `mcp-cli-parity` | A CLI command and its MCP tool agree on required inputs and defaults. |

Later rules extend this seed set, and thresholds are tuned as rules are built; the built
rules and their current measurements are listed in [scripts/ux-rules/README.md](../../../../scripts/ux-rules/README.md).

Rules that need the live data shape (the backlog-forecast unavailable reasons) are written
against API-shaped fixtures rendered in the browser, like the existing dashboard browser
tests, so they do not depend on what the live store happens to hold.

Delivered follow-ups extend this seed set:

| Capability | Current source | Delivery |
|------------|----------------|----------|
| Text occlusion, overflow, wrapping, padding, leading and typography measurements | [ui/](../../../../scripts/ux-rules/ui/), [README rule table](../../../../scripts/ux-rules/README.md) | [ORB-20528] added text rules; [ORB-20536] added narrow-prose detection and experiment-detail coverage |
| Durable screenshots on findings after script scratch cleanup | `step.mjs`, `rule_findings.rs` | [ORB-20867] connected bounded evidence transport to the filer |
| Producer-declared defect groups and compact, lossless reporting | [lib/filing-report.mjs](../../../../scripts/ux-rules/lib/filing-report.mjs), `rule_groups.rs` | [ORB-21111] grouped proven shared defects; [ORB-21236] reconciled this scope's filing contract |
| Content-based short-help comparison | [cli/short-help-shorter.mjs](../../../../scripts/ux-rules/cli/short-help-shorter.mjs) | [ORB-21634] stopped treating layout padding as extra help content |
| Notices view and dashboard route coverage | [views.toml](../../../../crates/orbit-web/visual/views.toml), [dashboard_assets.rs](../../../../crates/orbit-web/tests/http_api/dashboard_assets.rs) | [ORB-21637] added Notices fixtures and a route-coverage guard |

### The runner

The runner, delivered at **scripts/ux-rules/run.mjs** by [ORB-19974] and
extended for UI by [ORB-19975], runs with the kit's `node` and pinned Playwright:

```sh
. "${ORBIT_BROWSER_KIT_ENV:-$HOME/.local/chromium-deps/env.sh}"
node scripts/ux-rules/run.mjs --surface ui --base-url http://127.0.0.1:7878 \
  --out "$ORBIT_SCRATCH_DIR/ux-rules"
node scripts/ux-rules/run.mjs --surface cli --orbit "$(command -v orbit)" \
  --out "$ORBIT_SCRATCH_DIR/ux-rules"
```

- **UI against live, read-only.** By default UI rules run against the live dashboard
  (`--base-url`), as `ux-review-ui` does today, because real data is what exposes long
  tables and overflow. A rule never presses a control that POSTs: the runner blocks every
  non-GET request in the browser context and records it as an `error` of the rule that
  sent it. `--fixture` uses the manifest's fixture server instead, for rules that flap
  on live data.
- **Website** targets run against `npm run preview` in `website/`, light and dark.
- **CLI in scratch.** CLI rules run against a fresh `orbit init` under the output
  directory, with `--root` pointing at a scratch Orbit root, never the live store.
- **Determinism.** UI contexts use the capture driver's settings, originally defined in
  [visual review §4.2](../visual-review/2_design.md#42-determinism): fixed viewport and
  device scale, `reducedMotion`, animations off, UTC and `en-US`. PTY rules set the width
  through the PTY and record the width the renderer reported, not `COLUMNS` alone.
- **Output.** `ux-rules.json` plus evidence files:

```json
{
  "schema_version": 1,
  "surface": "ui",
  "commit": "…", "host": "hm_…",
  "kit": {"playwright": "1.x.y", "browser_revision": "…"},
  "target": {"base_url": "http://127.0.0.1:7878", "mode": "live"},
  "results": [{
    "rule": "ui.panel-body-padding",
    "target": {"view": "audit-diagnostics", "width": 375, "theme": "dark", "state": "default"},
    "status": "fail", "severity": "medium",
    "measurements": {"selector": ".lifecycle-diagnostics .tile-body", "padding_left_px": 0,
                     "sibling_padding_left_px": 16},
    "evidence": ["evidence/ui.panel-body-padding/audit-diagnostics-dark-375.png"],
    "fingerprint": "ui.panel-body-padding|audit-diagnostics|dark|375|default"
  }],
  "summary": {"pass": 412, "fail": 3, "error": 0, "skipped": 6}
}
```

The fingerprint is the rule id and the target (view, theme, width and state for UI; target
id and argv for CLI), never a measurement or the failing element's selector, so the same
aggregate target keeps one fingerprint while its numbers or its first failing element change. The
selector stays in `measurements`.

The script adapter from [ORB-20565], extended by [ORB-20867], exports evidence to declared `ORBIT_SCRIPT_OUT` outputs before removing
surface scratch. Content SHA-256 names deduplicate equal captures, with a finite bound of
64 unique files × 1 MiB. Evidence paths in the merged report name those output members;
the standalone runner report above still uses paths relative to its output directory.
Malformed, missing, symlinked, escaped and over-budget evidence fails explicitly. Operators
reduce captures or split runs on exhaustion, and update/regrant existing script manifests
with `files.outputs: {max_files: 64, max_file_bytes: 1048576}`. Read/network grants stay unchanged.

### Producer-declared defect groups

[ORB-21111] delivered producer-declared groups: a result may declare
`defect: {version: 1, key: "stable-cause"}`. The generic filer treats
surface, rule, version and key as an opaque group identity. Each result remains a separate
member observation with its original target, fingerprint, status, measurements, severity
and screenshot references. UI member results keep the former aggregate fingerprint in
`original_fingerprint`; the aggregate API stays stable.

The producer must prove equivalence: unique semantic element/component identity plus a
fixed check discriminator for layout; bounded method, endpoint, status/failure class and
source context for console failures. Meaningful query values are retained. Cross-page
layout grouping needs an explicit shared component; unknown or ambiguous evidence is
separate. The filer does not infer causes from selectors, status codes or model output.

The owner stores the merged member registry in `rule-findings/state.json`. Every known
member must appear and pass in the current report before one repair comment can be added;
missing, skipped or errored members do not certify repair. A disappeared unmeasured cause
stays unresolved. Evidence union includes lower-severity members and newly seen variants
on existing owners. A bounded workspace advisory lock encloses ownership lookup, creation,
registry/evidence reconciliation and comment comparison across processes. Creation embeds
a recovery seed in its description, allowing replay after interrupted artifact attachment.
Only open statuses own findings; terminal matches remain historical. Existing matching
open owners bind deterministically and other matches are reported for operator disposition,
without lifecycle changes. Grouping precedes severity selection and the new-task cap.
Run output distinguishes raw observation counts, declared defect groups and filed tasks.

A full UI sweep measures tens of thousands of member observations, more than the 4 MiB
surface report and 1 MiB script stdout budgets, so the pipeline's first step,
`prepare_rule_findings`, reads (never writes) the defect groups open owners track. The
producer reports every failing, error and skipped observation, every observation of a group
that fails in this run or is tracked, and one compact record per non-failing aggregate target;
it only counts untracked passing members. The complete raw report is kept losslessly as gzip
parts of at most 1 MiB among the script's declared outputs, sharing the 64-output grant with
screenshots. Core checks the parts against the producer's persisted outputs and never
inflates them. Budgets are not raised and nothing is truncated: a document that cannot fit
refuses the step. Successful HTTP responses are passing cause observations, never
diagnostics, so static resources cannot exhaust the bounded request context; a genuine
overflow is still a `diagnostic-limit` error with no pass credit. A failure with no stable
cause identity stays on its aggregate fingerprint (and with its legacy owner) instead of
minting per-member tasks. A tracked console or page-error cause is credited a pass on a page
whose console scope completes clean; element rules make no absence claim. Once an owner
tracks a group, only the group's own result can post its repair comment, and evidence an
interrupted filing lost is reported per owner instead of failing the whole filing.

### Filing

A generic deterministic activity, `file_rule_findings`, reads a results file and keeps one
task per declared defect group or unannotated fingerprint. It knows nothing about UI or CLI: any workspace script that writes the
schema above can use it.

| Result | Open task with this fingerprint | Effect |
|---|---|---|
| `fail` | none | File a `bug` task: title from the rule, description with the target, measurements and how to reproduce (the runner command with `--rule` and the target), evidence attached as artifacts, tags `ux-rules`, `ux-rule:<id>` and the rule's surface tags, `context_files` from the rule's declared source paths, status `proposed`. |
| `fail` | exists | Comment with the new measurements when they changed; otherwise nothing. |
| `pass` | exists | Comment once: the rule passes at this commit, with the measurements. No status change: the operator or the task's own delivery closes it. |
| `error` | — | One task per rule, not per target, tagged `ux-rules-error`: the rule is broken. |

- **Durable evidence.** The job binds `evidence_step: run` and
  `evidence_files: "{{ steps.run.files }}"`. The filer uses its host-attested consumer run,
  the exact executing definition's direct producer index and successful checkpoint, and
  the existing output-set verifier (workspace, run/resume lineage, producer record and
  digests). It attaches only named, bounded members after scratch cleanup. Substitution,
  missing checkpoints and unsupported loop/parallel producers refuse before task mutation.
  Standalone evidence directories are confined to the workspace; paths alone never confer
  host read authority. Repeated findings retain their original attached evidence and dedup
  behavior; a pass only comments and does not change task status.
- **Cap.** At most `ux_rules.max_new_tasks` (default 10) new tasks per run, highest severity
  first; the rest are listed in the run's results and filed on later runs.
- **Fingerprint storage.** The fingerprint is a task field written at filing
  (`rule_fingerprint`), so a lookup is an indexed query and a retitled task keeps it.
- **Severity floor.** Results below `ux_rules.file_at` (default `low`) are recorded only.

### The routine

```yaml
# .orbit/routines/ux-rules.yaml (seeded disabled)
enabled: false
trigger: {cron: "40 6 * * *", missed_run: skip}
target: job:ux_rules_pipeline
policy: {timeout_minutes: 60, overlap: forbid}
```

`ux_rules_pipeline`, delivered by [ORB-19976] and extended by [ORB-21111], has
three steps: `prepare_rule_findings` reads tracked owners, a
[script step](../../script-steps/1_overview.md) (`script:ux_rules_runner`) runs the
runner for each configured surface, and `file_rule_findings` files its output.
[ORB-20565] supplied the adapter and manifest template; an operator copies the
template, substitutes host paths and grants the script. It uses script
steps' Linux execution phase, which has landed; that phase has no network, so a live
dashboard on host loopback is out of reach until a network phase exists, as
[ORB-19985] established for open question 1.
Phase 1 below also lets the two auto-tasks run the runner themselves.

### What the auto-tasks keep

Once the rules exist, `ux-review-ui` and `ux-review-cli` change:

- **Read first.** Run the runner (phase 1) or read the latest routine results (phase 3), and
  treat every `fail` as known: no re-measuring, no re-filing.
- **Judgement only.** Clarity, jargon, empty-state copy, wasted space, confusing flows,
  discoverability, docs accuracy against `--help`: findings no rule can decide.
- **Propose rules.** A judgement finding that is really a measurement is filed as a
  `ux-rules` task to add the rule, not as a UI fix only.
- **Prompt appendices move.** The 2026-10-29 sections become rules
  (`no-horizontal-overflow`, `panel-body-padding`, `help-alignment`, the forecast fixture
  rule) and are deleted from the prompts in the same change.
- **Cadence and size.** With measurement gone, both can drop to `medium` and run weekly; the
  routine runs daily.

### Configuration

| Key | Default | Meaning |
|---|---|---|
| `ux_rules.surfaces` | `[]` | Surfaces the routine runs (`ui`, `cli`). Empty disables it. |
| `ux_rules.runner` | `"scripts/ux-rules/run.mjs"` | The runner, as a granted script. |
| `ux_rules.ui_base_url` | `"http://127.0.0.1:7878"` | Live dashboard URL for UI rules. |
| `ux_rules.max_new_tasks` | `10` | New tasks per run. |
| `ux_rules.file_at` | `"low"` | Lowest severity filed. |
| `ux_rules.disabled` | `[]` | Rule ids whose results are recorded only, not filed; the runner still runs them. |

### Surfaces

- **`ux-rules.json`** attached to the routine's run, and the evidence files.
- **`orbit run show`** for the routine's run: pass, fail, error and skipped counts, and the
  tasks filed or commented.
- **Filed tasks** carry `ux-rule:<id>`, so `orbit search --tag ux-rule:ui.contrast` lists one
  rule's open findings.

## Non-goals

- **A rule DSL.** Rules are code. A declarative format would need its own engine and would
  still need an escape hatch for every second rule.
- **Rules in the delivery gate.** They run on a schedule; the delivery gate gets no
  required check from them.
- **Rules in Orbit core.** Rules and the runner are workspace files. Core gets only the
  generic results schema and `file_rule_findings`.
- **Replacing the judgement reviews.** The auto-tasks stay; they get smaller.
- **Auto-closing tasks.** A passing rule comments; it never transitions a task.

## Concerns and honest limitations

- **Live data moves.** A rule that passes on today's store can fail tomorrow because a task
  title got longer. That is often a real defect, but it also makes results vary run to run.
  Fingerprints keep one task per defect; a rule that flaps on data moves to `--fixture`.
- **Rules can be wrong about intent.** A deliberately dense toolbar fails `control-size`.
  The rule carries an allowlist of selectors with a reason, reviewed like code.
- **Selectors couple rules to markup.** A refactor that renames classes can turn rules into
  `skipped` (the target selector matches nothing). The runner reports a rule that matched no
  element on any target as `error`, so silent coverage loss is visible.
- **Script steps have no network phase.** Their Linux execution phase has landed, so the
  routine can run, but only on the CLI surface and fixture-mode UI targets. Phase 1 gets
  most of the value without it.
- **Loopback access.** Standalone UI runs can reach a live dashboard. The contained
  routine uses fixture UI because [ORB-19985] established that network `none`
  also excludes host loopback; it cannot certify the current live dashboard.

## Phasing

1. **Runner, schema and CLI rules — delivered by [ORB-19974].** The runner
   (**scripts/ux-rules/run.mjs**), results schema, PTY driver and CLI rules are
   landed. The operator prompt handoff for `ux-review-cli` remains pending.
2. **UI rules and the view manifest — delivered by [ORB-19975].** The view manifest format and Orbit's dashboard and
   website manifests (format originally defined in [visual review §3](../visual-review/2_design.md#3-the-view-manifest)),
   the capture driver's browser-context settings, and the UI rule set, including the
   forecast fixture rule are landed. The operator prompt handoff for
   `ux-review-ui` remains pending.
3. **Routine and filing — delivered by [ORB-19976].** `file_rule_findings`, the
   `rule_fingerprint` field, `ux_rules_pipeline` and the disabled daily routine
   are landed. [ORB-20565] supplied the adapter/template; [ORB-20867] persisted
   evidence, and [ORB-21111] added owner preparation and grouped filing.
   Installation and routine enablement are host-specific; applying the
   review-prompt handoff remains the next step.
4. **Later.** File only when needed: rules for other workspaces' UIs and a
   dashboard view of rule results over time. Fixture mode already shipped in
   [ORB-19975].

## Open questions

1. **Loopback from a script step — resolved by [ORB-19985].** Network `none`
   excludes host loopback. The contained UI surface uses fixtures; live access
   waits for a network phase.
2. **Where CLI rules live — resolved by [ORB-19974].** The delivered rules live
   in `scripts/ux-rules/cli/` beside the UI modules and share one runner.
3. **Close on pass?** A rule that passes on two consecutive runs could move its task to
   `review` for the operator. This scope only comments.

## Acceptance (feature level)

- `node scripts/ux-rules/run.mjs --surface cli` against a scratch workspace writes a
  schema-valid `ux-rules.json` with a result per rule and target, and never touches the live
  store.
- `--surface ui` against the live dashboard writes results for every manifest view at every
  rule's widths, issues no non-GET request, and records a rule that matched no element as
  `error`.
- The 2026-10-29 regressions are each caught by a rule: the Implementers panel overflow, the
  Lifecycle diagnostics padding, the grouped-help misalignment and the forecast unavailable
  reason.
- Two runs on an unchanged commit and store produce the same fingerprints.
- `file_rule_findings` files one task per new failing defect group or unannotated
  fingerprint up to the cap, comments instead of filing for an open one, and comments once
  when it passes.
- `ux-review-ui` and `ux-review-cli` prompts no longer measure what a rule measures, and
  their pass reads the rule results.

## Task References

- [ORB-19681] — supplied the CLI-review baseline for this design.
- [ORB-19682] — supplied the UI-review baseline for this design.
- [ORB-19974] — delivered phase 1's rule runner, results schema and CLI rules.
- [ORB-19975] — delivered phase 2's view manifests, browser settings, UI rules and fixture mode.
- [ORB-19976] — delivered phase 3's rule-findings filer and disabled routine, with an operator prompt handoff.
- [ORB-19985] — delivered Linux script execution and established that network `none` excludes host loopback.
- [ORB-20528] — added text occlusion, overflow and typography rules.
- [ORB-20536] — added narrow-prose detection and experiment-detail coverage.
- [ORB-20565] — shipped the script adapter and operator manifest template.
- [ORB-20867] — retained bounded screenshot evidence on filed findings.
- [ORB-21111] — grouped proven shared defects and added owner preparation and compact reporting.
- [ORB-21236] — reconciled the scope's filing promises with producer-declared defect groups.
- [ORB-21634] — compared short and long help content without layout-padding false positives.
- [ORB-21637] — added Notices coverage and a dashboard-route manifest guard.
- [ORB-22807] — removed visual review; ux-rules keeps the view manifests and capture driver.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
