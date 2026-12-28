<!-- canon index generator 4: written by canon from STD-06.md, its subgroups and rules.toml; do not edit -->

# STD-06 index

## common

### Where designs live

- R1 · review · Each designed feature MUST have exactly one folder, `docs/design/<feature>/`.
- R2 · review · Each designed feature MUST keep its own folder under docs/design/<feature>/ and scaffold 1_overview.md, 2_design.md and…
- R3 · review · A feature folder MUST NOT hold a `README.md`, roadmap, changelog or tutorial, or any top-level file other than the four…

### Frontmatter and stage

- R4 · review · Every numbered doc MUST start with YAML frontmatter carrying `title`, `owner` (the accountable person or agent family),…
- R5 · local · The entry doc, `1_overview.md`, MUST carry `stage`, one of:
- R6 · review · The entry doc MUST carry `next`: one line, at most about 100 characters, naming what has to happen next and the task th…
- R7 · review · `stage` and `next` MUST change in the same change that moves the feature: the change that approves the first implementa…
- R8 · review · Body text MUST NOT contradict `stage`.
- R18 · local · The entry doc MUST carry `id`, a permanent design number `DS-nn`, given once in the order designs begin within the repo…

### The board

- R9 · local · The project MUST generate standalone `docs/design/FEATURES.md` from entry frontmatter by `stage` with `next` and owner.

### Decisions

- R10 · review · A `4_decisions.md` entry MUST be admitted through one of two doors:
- R11 · review · A decision entry is addressed by its unique `##` title.
- R15 · review · A design doc tracked in a public repository MUST NOT quote a person's chat words.
- R16 · review · Each `4_decisions.md` entry MUST carry a `**Principles:**` line naming, as `CP-n`, the canon principles (`docs/standard…
- R17 · review · A new prompt, brief, record, comment, report or tool output MUST state, in its task or design doc before it ships: who…

### Tasks and progress

- R12 · review · Every task that implements, repairs or retires part of a designed feature MUST carry the feature slug as a tag, set whe…
- R13 · review · Live progress (open, in-flight, blocked and done counts) MUST be read from the tracker by the feature tag, never copied…

### Retirement

- R14 · review · A feature that is gone for good MUST either be deleted with its inbound links fixed, or archived: `status: Deprecated`,…
