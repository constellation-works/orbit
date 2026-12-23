# Machine checks — STD-07 UI and UX

The gate that enforces each rule in [STD-07](STD-07.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only.

The automated gates are Orbit's UI rule set, `scripts/ux-rules/ui/*.mjs`. It runs by hand with `node scripts/ux-rules/run.mjs --surface ui` against a live URL or a fixture, and in the QA full sweep's `ux-measurement-browser` scenario. A project without that runner does the same review by hand at 375px, 768px and 1440px in each theme it ships.

The principles (P1–P8) have no gate of their own. They are checked through the rules each one lists and, for a case no rule covers, in review, citing `STD-07 §Pn`.

| Rule | Gate |
|---|---|
| R1 | `ui.sibling-spacing`, `ui.cramped-padding`, `ui.panel-body-padding` |
| R2 | `ui.even-row-panels`, `ui.aligned-starts` |
| R3 | `ui.aligned-starts` |
| R4 | `ui.text-overflow`, `ui.text-occlusion`, `ui.no-horizontal-overflow` (375px included) |
| R5 | review-only: open, load and dismiss each transient element, and compare neighbour positions |
| R6 | `ui.control-size`; review and browser check at narrow and wide widths (375px, 768px, 1440px): adjacent or shared-function buttons share one rendered height (`getBoundingClientRect().height`) on a single line at matching computed font size, with comparable widths where content permits |
| R7 | review-only |
| R8 | `ui.undersized-text`, `ui.heading-rhythm`, `ui.tight-leading`; sibling font size and weight are checked in review |
| R9 | `ui.cramped-wrap` |
| R10 | `ui.contrast` (text); section and idle-element separation is checked in review |
| R11 | review-only: no colour literal outside the token file |
| R12 | review-only |
| R13 | `ui.bounded-length` |
| R14 | `ui.bounded-length`; the untruncated-error exception is checked in review |
| R15 | review-only |
| R16 | review-only |
| R17 | review-only |
| R18 | review-only |
| R19 | review-only: check each chart against the table or ranking it summarises |
| R29 | review-only: no panel whose body is one figure and a caption |
| R20 | review-only |
| R21 | `ui.console-clean` (no error noise); expiry and dismissal are checked in review |
| R22 | review-only |
| R23 | `ui.no-horizontal-overflow` at the manifest widths; second-column use is checked in review |
| R24 | review-only |
| R25 | review-only: the task links the approved mock |
| R27 | review-only at 375px, 768px and 1440px; a candidate for a new `ui.orphan-row` rule (count the items on each row of a wrapping flex or grid container, and fail when the last row holds one item and the rows above hold more) |
| R28 | `ui.aligned-starts` covers left edges; right edges are review-only at 1440px. A candidate for extending `ui.even-row-panels` to compare the right edges of stacked siblings |
| R30 | review-only: one CSS class or component per kind of element, never restyled per view; `ui.cramped-wrap` catches wrapped step labels |
| R31 | `ui.nested-card` |
| R32 | review-only: hover and focus each step, chip, icon and shortened button, and check the bubble adds unseen detail or the full name of an ambiguously shortened label (R41) and fits its text. A candidate for a `ui.redundant-tooltip` rule (fail when a tooltip's text is the visible label plus a state word) |
| R33 | review-only |
| R34 | `ui.text-occlusion` where it reaches SVG text; otherwise review-only, with the densest real dataset |
| R35 | review-only at 768px and 1440px. A candidate for a `ui.chart-text-scale` rule (compare the computed size of SVG `text` with the page's body and muted text) |
| R36 | review-only: read the ranked column down each tied group |
| R49 | review-only |
| R37 | review-only: compare the control with the previous release in the PR's screenshots |
| R38 | review-only at 768px and 1440px. A candidate for a `ui.early-wrap` rule (for a wrapping flex row of controls, fail when it has more than one line and its first line plus the next item would fit its column plus the empty space beside it; also fail when a row that fits its column sits in a row of its own above the neighbouring column) |
| R39 | review-only at 375px, 768px and 1440px, and at a side panel's narrowest width: check peer button heights and computed font size stay equal without premature label shortening or unreadable type. Candidates for `ui.header-wrap` (more than one line box) and `ui.premature-shrink` (shrunk where full size fits) |
| R40 | review-only: read each inline list with two or more items, with and without icons. A candidate for a `ui.separator-spacing` rule (in an inline list, fail when a separator's left edge is more than 2px from the preceding item's visible content, or the gap after it is under 4px) |
| R47 | review-only: in each stacked list (a comment thread, a list of cards or panels), the last item ends where its content ends and no stacked item fills leftover height in its parent; scroll areas, editors and plots are exempt. |
| R48 | review-only: a panel that repeats under every tab sits above the strip or in the one tab it serves |
| R41 | review-only at narrow and wide widths (375px, 768px, 1440px): hover, keyboard-focus and touch each button (including disabled ones) to verify no general help bubble appears, ambiguously shortened labels reveal only their full name on hover/focus/touch with full accessible name, and unshortened buttons carry no tooltip. Candidate `ui.button-help` allows only this full-name reveal |
| R46 | review-only |
| R42 | review-only at 375px, 768px and 1440px: compare each select with its longest option, check peer buttons maintain equal height and comparable content-based widths, and verify computed font size is not shrunk where content-based label shortening preserves one line. Candidate `ui.content-width` rule |
| R43 | review-only: on each multi-column page, select a tab or item in each secondary region at full width, then narrow to one column and reload there. A candidate for a `ui.collapse-keeps-primary` rule (after a secondary-region interaction at 1440px, resize to 375px and fail when the primary region is not visible) |
| R44 | review-only: open each dismissible surface, press Esc and confirm it closes; confirm its close button reads "esc" and its accessible name names what it closes |
| R45 | review-only: in each view, prose (descriptions, comment bodies, reasons, messages) uses the step below the strongest text colour, and no title shares a colour with the prose under it |
| R26 | review-only: the fix task quotes the correction and names the rule, or the friction it filed |
| R50 | review-only: the change says in which states it was checked, and names the other elements that use a style or state it changes |
