# Why — STD-09 project docs

Why each rule in [STD-09](STD-09.md) exists, tied to what was observed where there was something. Read the entry for a rule when its intent is unclear or before deviating. The rules themselves are in `STD-09.md`; this file explains them and adds none.

The standard starts from the owner's direction in the chief's chat on 2026-11-21: Orbit's README.md is the model, being succinct, short, linking to important docs and carrying badges and a centred logo, with a demo video optional. Orbit's README at `e83ed04050` is the base. The READMEs measured that day: Orbit 121 lines and 1,038 words, nebula 133 and 984, scribe 394 and 3,135, constellation-site 206, orbit-decision-mail 194.

- **R1 (front page).** scribe's README grew to 3,135 words by holding the manuals for its Codex plugin, its Claude Code package and its tmux popup (lines 157–328). A README that tries to be the manual is read by nobody to the end.
- **R2 (size).** "Succinct, short" needs a number or it erodes one paragraph at a time. The limits sit about a fifth above Orbit's README, which the owner named as the right size, and nebula's fits too.
- **R3 (header).** The owner asked for a centered logo. The order is Orbit's. A linked logo gives the reader the project's home in the first element.
- **R4 (badges).** The owner asked for badges. Version and licence are the two facts a reader checks before installing. More than five badges wrap into a second row and stop being read. Orbit's docs badge is fixed text that repeats the logo's link, which is why computed values are preferred.
- **R5 (description first).** In Orbit's README the tagline is a slogan ("Agents write. Orbit delivers.") and the sentence saying what Orbit is sits under an 880-pixel demo. A reader on a registry page or a phone sees a logo and an animation before learning what the project is.
- **R6 (demo).** The owner made the demo video optional. One demo keeps the page short. Orbit's demo alt text is about 160 words, which a screen reader reads in full and nobody edits.
- **R7 (order).** The order is Orbit's, with its link-only sections removed (§R9). A fixed order lets a reader who knows one constellation project find the quick start in another.
- **R8 (quick start).** Orbit's quick start reaches a merged pull request in two commands and one paragraph, and keeps the by-hand route in a collapsed block. Its one paragraph holds five steps in prose, which is the most a reader follows without numbering.
- **R9 (no link-only sections).** Orbit's README has three headings (crews and complexity routing, MCP and authority, where state lives) whose bodies are one or two sentences of links, and a table row that links to one of them, which then links onward.
- **R10 (learn more).** Linking to important docs is the owner's third point. A bare link list does not tell the reader which doc answers the question in hand.
- **R11 (closing sections).** Contributors and licence checkers look at the end of the page. Orbit has a `SECURITY.md` that its README does not link.
- **R12 (links resolve).** A README links more files than any other doc, so a renamed doc or heading breaks the front page silently. Orbit's `scripts/docs/check-doc-links.py` checks Markdown links and heading anchors in CI. It reads HTML attributes too, because the logo and demo in the centered header are linked from HTML.
- **R13 (no ageing figures).** Orbit's demo alt text states that 6,894 tasks were done in 30 days, 47 auto-task definitions and 11,190 tasks, as of the day it was recorded. Each figure is wrong a day later and none is regenerated.
- **R14 (status once).** Orbit says it is pre-1.0 only in the changelog bullet of its last list, where a reader deciding whether to adopt will not look.
- **R15.** Scribe standard-9: the shared-docs cluster of the project-docs widening; the README joins a group of common docs that share one front matter (scribe standard-9, ORB-27809).
- **R16.** Scribe standard-9: the index is generated from the summaries, so it cannot drift from them (scribe standard-9, ORB-27809) (ORB-34975).

A complete list in the generator's order is no map: in Orbit's, the first entries a newcomer met were the project's principles. The catalogue stays, and the start page takes over as the way in (ORB-34975).

The feature board provides the entry point to feature designs without duplicating every design document in the documentation index (scribe standard-30).
- **R17.** Scribe standard-9: links resolve across the group, not only in the README (extends §R12) (scribe standard-9, ORB-27809).
- **R18.** Scribe standard-9: one changelog shape across the group (scribe standard-9, ORB-27809).
- **R19.** Scribe standard-9: a breaking change carries its migration in the changelog itself (scribe standard-9, ORB-27809).
- **R20.** Scribe standard-9: the changelog reflects merged work, not task bookkeeping (scribe standard-9, ORB-27809) (ORB-41101, ORB-34277).
- **R21.** Scribe standard-9: one architecture map per repository, with its edges in one place (scribe standard-9, ORB-27809).

Scribe standard-40: R21 named what the root file must hold but not what it must not, so canon's root `ARCHITECTURE.md` grew to 378 lines (template v43) with a module tree per crate, duplicating the per-component pages R23 already requires; Daniel's correction was that the root file should be a slim overview that references `docs/architecture/` (scribe standard-40).
- **R22.** Scribe standard-9: the table is enforced, not just written (scribe standard-9, ORB-27809).
- **R23.** Scribe standard-9: the multi-component layout, with the exemplar codebases/orbit/ARCHITECTURE.md and docs/architecture/ (scribe standard-9, ORB-27809).
- **R24.** Scribe standard-9: runbooks are command-first and single-purpose (scribe standard-9, ORB-27809) (ORB-34975).

A reader in trouble first needs to know that this is the right runbook, so two sentences come before the command. The rule no longer forbids a README in a runbook directory, because §R32 asks for one that lists the runbooks by subject (ORB-34975).
- **R25.** Scribe standard-9: the security policy is part of the common docs group (scribe standard-9, ORB-27809).
- **R26.** Scribe standard-9: the contributing guide is part of the common docs group (scribe standard-9, ORB-27809).
- **R27.** Consistent source lines eliminate reflow noise in rule diffs and make a citation or search return the complete block (scribe standard-19).
- **R28 (runbook naming).** The owner asked to revise the runbook filename convention (quoting `R<nn>-<title>.md`) and confirmed the `RB-` prefix because `R<nn>` collides with rule citations (`STD-nn §Rn`) and existing runbook ids already use `RB-<nn>-<slug>`; never reusing `nn` keeps citations stable when a runbook is retired (scribe standard-10, ORB-28209). Moved from STD-13 §R1 (retired into STD-09@4).
- **R29 (created_date and updated_date).** Recording both dates lets any reader see when a doc was written and when it last changed using one consistent key pair across design docs, standards, runbooks and domain docs, instead of mixing `created`, `updated` and `last_updated` (scribe standard-10, ORB-28209). Moved from STD-13 §R2 (retired into STD-09@4).
- **R30 (last_validated).** A wording or metadata edit updates `updated_date` without re-running every command or verifying code claims; keeping `last_validated` separate preserves honest validation status (scribe standard-10, ORB-28209). Moved from STD-13 §R3 (retired into STD-09@4).
- **R31.** Readers had many pages and no way to the one they wanted. Orbit held 561 pages under `docs/`, about 41 of them for its users. Its index opened with two guides, then principles and lessons, and never linked the website that holds its guides for newcomers (ORB-34975).
- **R32.** A reader picks a page from one line about it. Grouped by subject (CP-6), everything about hosts is in one place. Grouped by kind, it is spread over guides, runbooks and designs. A script may generate the list from the summaries (§R15) (ORB-34975).
- **R33.** Orbit has 376 design records and about 41 pages for its users, so a newcomer who browses meets a record first. Three links are enough for start page, folder, subfolder and page (ORB-34975).
- **R34.** Agents wrote two sets of Orbit's pages. The website's, written for a newcomer, have paragraphs of about 22 words. The configuration pages name no reader, and theirs have about 61. The one on crews changed 15 times in the 11 days after it was created. A named reader tells the next writer what to leave out (ORB-34975).
- **R35.** A reader decides in the first lines whether this is the right page. Long pages that open with background do not say what they contain (ORB-34975).
- **R36.** Six of Orbit's 82 pages over 400 lines opened with a contents list, and most of the rest are records. The limit counts words because a paragraph on one source line can hold hundreds; it is the README's own (§R2) (ORB-34975).
- **R37.** Every sentence on a page can be true and useful to someone while the one the reader needs is in the fourth paragraph. Order is what a reader cannot fix for themselves (ORB-34975).
- **R38.** Orbit's page on crews relied on "the default chain" and never said what it was. The writer knew, so the writer could not see the gap (ORB-34975).
- **R39.** The numbers are a judgement, tried on Orbit's pages. On nine website pages, about 11 of 600 paragraphs, list items and cells were over. On sixteen configuration pages, about 400 of 2,300 were. The caps catch the dense pages and leave the others alone (ORB-34975).
- **R40.** A page has no length limit, because a writer under one packs the same facts into fewer lines. A cap on a paragraph can do the same harm. The rewrite behind the example [below](#before-and-after) is a third longer than the section it replaces, and the owner found it easier to read (ORB-34975).
- **R41.** The caps alone can be met by cutting one long list item into four. In the example [below](#before-and-after), much of the gain came from a table: the reader finds their case in a column and stops there (ORB-34975).
- **R42.** Rewriting every page at once would cost more than it returns. A code change often adds one sentence to a long page. Making it rewrite the text around that sentence would bury the change, and a reviewer could not see whether a fact was lost (ORB-34975).

## Before and after

This is one point from Orbit's page on crews, as it stood and as it was rewritten (ORB-34975). Before, it was a list item of 77 words:

```text
- Provider limits at creation. Creation, crew clearing and complexity re-rates skip pool members covered by this host's live provider usage limits, before image capability filtering and weighting. If every positive-weight member is limited, the task stays unassigned for admission to retry; it does not fall back to another pool or the default crew. Once the reading resets, that member can be drawn again. An explicitly named crew keeps its assignment; admission applies the configured explicit-crew limit policy.
```

After, it is a row in a table of everything that takes a crew out of a draw, and two short paragraphs:

> | Cause | Effect |
> |---|---|
> | A live provider usage limit covers it | Skipped until the reading resets |
>
> If a usage limit covers every member of the pool, the task stays unassigned and admission tries again later. It does not fall back to another pool or to `default_crew`.
>
> A crew you named is not skipped by a usage limit. It keeps its assignment, and admission applies the configured policy for explicit crews.

Three things changed. The reader's question, "why was my crew not picked?", got a heading of its own. Cause and effect became a row to look up. The order in which Orbit filters, which few readers need, moved to the end of the page.
