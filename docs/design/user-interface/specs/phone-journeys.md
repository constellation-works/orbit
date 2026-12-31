---
type: design
summary: "Spec: Phone Journeys"
tags: ["user-interface"]
last_validated: 2026-12-26
created_date: 2026-12-24
---

# Spec: Phone Journeys

On a phone the operator is away from the desk. They want to know whether something needs
them, settle it, and put the phone away. This page says what each journey shows first and
the rules every slice follows. The frame (one header row, one bottom bar, gutters, widths)
stays as [compact-viewports.md](compact-viewports.md) has it.

The operator ordered this work on 2026-12-24 and left the judgement of its design to the
seat that builds it (STD-07 R25) [ORB-41307].

## What a walk found

All 32 views at 390×800 with the data of a busy workspace, on agent-main `ae9202644e`:

- No page scrolls sideways, and the bottom bar is in reach. The frame holds.
- No page answers "does something need me?". Attention sits under **More** and listed
  71 items in the words of the machine. Tasks counted 50 **Awaiting approval**, most of them
  held by agents on purpose.
- A task with an open decision opens on its pilot warning. The bar offers Reject, Run pilot,
  Triage and Archive, but not the answer.
- A running drain opens on ten label and value pairs; its steps are below the fold.
- Task titles are cut to one line with room for two.
- Analytics and Settings show up to seven rows of filters before the first figure.
- An incident notice took 100 of 800 pixels on 27 of the 32 views.

## The five journeys

| Journey | Shows first | Then |
| --- | --- | --- |
| Does something need me? | **For you**: what only the operator can settle, worked through from the top | One line that counts what is with agents or on hold |
| Answer a decision | The question, the choices and what each one does | Who asks and why, then the task |
| How is the drain? | One sentence: running, idle, stopped or stuck, and since when | Runs in flight, then the controls |
| What happened to this run? | The outcome in one sentence and the step it stopped at | Steps, then facts, then the raw text |
| Find and read a task | Title in full, state, the one action it waits for | Criteria, summary, then the rest |

### For you

A view of its own at `#for-you`, first in the bottom bar, and the start page at 760px and
below. The bar becomes **For you · Tasks · Drain · Jobs · More**; Health moves under More.
Wider screens reach the same view from the rail and keep Tasks as the start page.

- The task title leads the row, with the project and wait in smaller text.
  A request without a task shows its question. On a phone its card opens beneath the row.
  Press the row again, fold its group, or press Escape to close it. Refreshing
  retains the selection or leaves it closed.
- The card gives each answer its own row: the button, what it does, and whether it can be
  undone. Below 480px of detail width the words stand under the button.
- It lists only what waits for the operator, and closes with one line that counts the rest.
  Attention stays the complete list.
- Empty is the good case. It says that nothing needs the operator and when that was read.
- A host or source that did not answer is named above the list. "Nothing needs you" is never
  shown over a partial read.

### Who an item waits for

The view needs a fact that Orbit does not state today. Every attention item gets a typed
`awaits`:

| Value | Meaning | Items, for example |
| --- | --- | --- |
| `operator` | The settling act needs operator authority, a decision for the operator is open, or a person must act outside Orbit | Open decisions and act requests; blocks; a review that waits for approval, a completion hold or a review budget; a held delivery that only a new delivery settles; a pilot hold for operator work on a host; a host that needs a sign-in or does not answer |
| `agent` | An agent or Orbit settles it | Failed and stuck runs, red CI, frictions, pilot warnings, parked locks, pilot holds a re-pilot settles |
| `held` | Someone holds it on purpose | Held-ready tasks, a paused drain, held pilot warnings, maintenance notices |

It is derived from the item's kind and typed detail in one exhaustive match, never from the
words of a reason. A new kind does not compile without a value. What Orbit cannot classify is
`operator`: an item too many is seen, one too few is missed. The value of every kind, and the
rule it follows, is in
[attention-item](../../operator-attention/specs/attention-item.md#who-an-item-waits-for).

## Rules for every slice

1. **The answer first.** The first screen under the header holds the page's answer. Filters
   fold into one control that names what is set.
2. **Words first.** A row starts with what happened, in words. Ids and codes come after it.
3. **Two lines for a title.** Titles wrap to two lines before they are cut. A bracketed
   prefix moves to the muted line.
4. **Facts in one line.** A row has one line of facts. Label and value pairs belong on the
   detail page, on one row each (STD-07 R9).
5. **One control for one choice.** Windows, modes and views each have one form on all pages
   (STD-07 R30).
6. **Room to touch.** A control at 760px and below is at least 44px high, or has that much
   space of its own. A link inside a running sentence is the exception and keeps the line's
   height, so the sentence has no holes in it.
7. **One line for a notice.** It folds to its title. An open incident stays visible, with its
   whole title (STD-07 R14).
8. **Nothing lost.** What a phone moves behind a tap stays reachable there. The card of an
   act request shows all it shows on a wide screen.

Wider layouts do not change unless a slice says so. Who may approve, and how that is proven,
is outside this page.

## Slices

Each is one pull request, checked by hand at 360, 390 and 430px, light and dark, and at
1440px, with a picture before and after.

1. `awaits` on attention items, in the API, the CLI and MCP.
2. **For you** and the new bottom bar.
3. The decision first on its task, with **Answer** in the bar.
4. Attention and run failures in words, the raw text behind them.
5. The run page as a story: outcome, steps, facts.
6. Task rows with two-line titles, and what the list counts as awaiting approval (built: the
   badges read on the facts line, and a recorded hold is said on the row and counted in the
   group's head).
7. Filters folded on Codebase, Events and Metrics (built: one button names what is set).
   Settings, Reliability and Tools keep their controls.
8. One-row facts for auto-tasks, crews, jobs and errors (built: auto-tasks, the job catalogue,
   routines, errors and crews are two-line rows that open on a tap).
9. The folded notice (built: each banner row is one button that opens it in place).
10. The drain page says first how the drain is, then what is in flight (built: the
    third journey's sentence and run rows lead the Drain card).
11. A failed read says so once and covers nothing (built: one wording with the age
    of what is shown and the way out, and room at the end of a page for the
    floating message).
12. An Attention row starts with its sentence, and For you closes with one line
    for what agents hold (built; the drain has its own page, incidents their banner).
13. Room to touch, and nothing cut at the edge (built: `css/touch.css` gives each
    kind of control its 44px of height, links in running sentences excepted; titles
    take two lines; held rows, the hot files and the Metrics trends are laid out
    for the width). What is still cut is cut on
    purpose: a two-line title or sentence, a one-line preview that opens on a tap
    (health checks, log lines, the host on an Attention row), a figure's label,
    and the wide tables and diffs of Reliability, Forecast, incident evidence
    and scripts, which scroll in their own box.
14. The last pages answer first, with one line of facts (built: Incidents and
    Frictions open on their lists, with one line of the counts that are not zero and
    the filters behind one button; an event is a sentence and one line; a script's
    labels stand beside their values; a drain's warnings follow its steps; Fleet
    says in one sentence that this dashboard cannot change hosts).
15. A failed read says so where it was, and no control is narrow beside a neighbour
    (built: Reliability shows only its note; Settings › Machine keeps the last host
    readings with their time, and a redraw keeps the page's note; a Metrics read that failed is not headed
    "unavailable"; Attention's note names workspaces and says a sentence once; the
    narrow controls are 44px wide; an open task's action row stands clear of the
    floating message; Decisions folds its filters as Frictions does).
16. What a second walk could not read or reach (built: Settings opens as its
    section heads, and a value stands on one line with its source; an open task's
    chips wrap and say complexity and crew in words; a hold stands under the status
    steps; a Forecast task reads downward; the step timeline's time labels stand
    apart; Reliability wraps a tile's name and centres an empty chart; the drain's
    steppers sit in the middle of their box).
17. What a second walk found out of order or said twice (built: Routines lists the
    routines before the next hour and the clock; Agents folds its choices; every
    time window is one control; a failed read and an incident's title are said
    once; the friction filter button says which workspace is which; no wrapped
    line starts with a separator; waiting tasks and an opened Jobs row give each
    link a full row).
18. An open task says when Orbit cannot be reached (built: it covers the floating
    message, so the same sentence floats at the pane's foot, clear of any action
    row, without shifting the content or that row).
19. A send that loses its connection says it is not known whether it arrived (built: one
    wording for answers, approvals and other writes, the page reads again when Orbit is
    back, and For you names the chosen option).

## Task References

- ORB-41307 wrote this page.
