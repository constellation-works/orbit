<!-- canon index generator 4: written by canon from STD-07.md, its subgroups and rules.toml; do not edit -->

# STD-07 index

## common

- P1 · One thing, once, in few words.
- P2 · Nothing moves unless the operator moved it.
- P3 · Even edges are correctness, not polish.
- P4 · Every value is derived, never guessed.
- P5 · Use the room there is.
- P6 · The answer first, the evidence one step away, both honest.
- P7 · State lives on the thing.
- P8 · Corrections become structure.

### Layout and alignment

- R1 · local · Sibling elements of the same kind MUST share padding and gaps: rows, cards, buttons, headings and the space after them.
- R2 · local · Panels placed side by side MUST share their top and bottom edges and inner insets.
- R3 · local · Rows in a repeated list or grid MUST share one column grid, so that chips, cells, badges and actions line up across row…
- R4 · local · Content MUST stay inside its container: text wraps instead of overflowing, no element draws over another, and the page…
- R5 · review · The layout MUST NOT shift when content appears, changes or disappears.
- R6 · local · Peer controls MUST be the same kind of input and MUST match in rendered height, and selects MUST be no taller than the…
- R7 · review · Close, Back and panel-level toggles MUST sit at the top right of their panel, beside the related header actions.
- R27 · review · A row of tiles, cards or stats MUST NOT leave an orphan: a lone item wrapped onto a row of its own at any supported wid…
- R28 · local · Blocks stacked in one column MUST share that column's width.
- R30 · review · One kind of element MUST look the same wherever it appears.
- R31 · local · A container MUST NOT sit inside another container unless the inner one marks a real distinction: a different kind of co…
- R33 · review · Secondary metadata about an item MUST go on its own line under the item's primary label, aligned with that label, in a…
- R40 · review · Items in an inline list (ids, links, tags) MUST be separated the same way everywhere: the separator sits directly after…
- R47 · review · A container's height MUST come from its content.
- R48 · review · Everything shown under a selected tab MUST belong to that tab.

### Typography

- R8 · local · A view MUST use one type scale: elements of the same kind share size, weight and family.
- R9 · local · A label MUST sit on the same row as its value, not on a row of its own above an indented value.
- R35 · review · Text inside a chart MUST use the page's type scale.

### Colour and theme

- R10 · local · Adjacent sections and idle elements MUST be told apart by a visible boundary or a background step.
- R11 · review · A colour MUST mean one thing everywhere.
- R12 · review · Each product MUST declare its default theme (light or dark) in its design docs and apply it consistently across its vie…
- R45 · review · A text colour MUST follow the text's role, not its length or its view.

### Words

- R13 · local · Screens MUST use minimal words.
- R14 · local · A status line MUST fit on one line.
- R15 · review · A label MUST be short and MUST NOT repeat context the screen already shows.
- R16 · review · A screen MUST show each piece of information once, and only what the operator acts on.
- R32 · review · A hover tooltip MUST add something the screen does not already show: the full text of a truncated or shortened label, a…
- R41 · review · A button MUST NOT show a hover or focus help bubble or a native tooltip explaining what it does or why it is disabled.
- R46 · review · Screens MUST prefer abbreviations in labels, units and values where unambiguous to the intended reader; otherwise use t…

### Data display

- R17 · review · A view MUST put the answer first and collapse the detail.
- R18 · review · Where a shape or trend matters, a view SHOULD show a chart, bar or sparkline instead of raw numbers or JSON.
- R19 · review · A chart MUST agree with the data it summarises.
- R29 · review · A summary figure MUST sit with the detail it summarises, in that panel's header or as its first line.
- R34 · local · A chart MUST label each mark with its name only.
- R36 · review · Rows that share a rank, band or group MUST be ordered by the figure the view ranks on, so that the column reads in orde…
- R49 · review · An action the operator is likely to take next, and any action whose omission would cost them, MUST be visible without o…

### State and feedback

- R20 · review · Live state MUST be shown on the item itself as a small pill, dot or tint, not as a new column or a sentence.
- R21 · local · Transient feedback MUST expire on its own and be dismissible.
- R22 · review · An empty state MUST say why it is empty.

### Responsiveness and interaction

- R23 · local · A view MUST use the width it has.
- R24 · review · Primary actions MUST stay reachable.
- R37 · review · Changing how a control behaves MUST NOT change how it looks.
- R38 · review · A row of controls MUST use the width available to it before it wraps.
- R39 · review · A panel's header row, a row of summary figures and a strip of tabs MUST stay on one line at every supported width.
- R42 · review · A control's width MUST come from its content, not a fixed size.
- R43 · review · When regions shown side by side collapse into one column, the page's primary region (the one its nav entry names, such…
- R44 · review · Every dialog, panel, drawer, popover or floating bar that Esc closes and that has a close button MUST label that button…

### Process

- R25 · review · A new view or a redesign MUST start from a mock the owner approves before it is built.
- R26 · review · Every UI correction the owner makes MUST be recorded as a UI fix task that quotes it.
- R50 · review · A UI change MUST be checked in the states it can affect, such as after a scope, filter or page switch, or at another wi…
