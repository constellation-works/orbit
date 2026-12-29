---
id: STD-09-project-docs
title: Project docs — a shared structure for the README and common repository documentation
summary: Normative rules for the README and common project documentation, including shared frontmatter, an index, links, changelog, architecture, runbooks, contributing and security.
tags: [standard, docs]
version: 9
status: active
concern: "Can a reader outside the project use the repository's documents?"
created_date: 2026-11-21
updated_date: 2026-12-28
last_validated: 2026-11-21
related: [STD-04-testing-and-verification, STD-11-agent-context]
---

# Project docs

These rules cover the root README and common repository documentation. They give readers a short front page and a consistent, navigable set of supporting docs.

Every rule is portable. The README minimum is a centered header with a version and a licence badge, a two-sentence description, a quick start, a list of doc links, and the contributing and licence lines.

Orbit is the worked example, not the audience. Orbit paths are relative to `codebases/orbit/`.

Other standards own the neighbouring rules, and this one does not repeat them:
- **Code architecture** is [STD-02](../STD-02-architecture-and-errors/STD-02.md); **feature designs** are [STD-06](../STD-06-design-docs-and-feature-tracking/STD-06.md).
- **Commands and examples that run as written** are [STD-04](../STD-04-testing-and-verification/STD-04.md) §R14, and a README claim the code does not uphold is STD-04 §R13.
- **Each fact once, detail reachable by reference** is [CP-4](../principles/principles.md) and [STD-11](../STD-11-agent-context/STD-11.md) §R30. This standard applies it to the README.

Lessons and RCAs have no rules of their own here until a second repository keeps them.

The keywords MUST, MUST NOT and SHOULD are normative. A rule marked *review-only* in [`checks.md`](checks.md) has no automated gate, so a reviewer enforces it.

This standard is a directory. This file holds the binding text: the rules, where they apply, and how to deviate. Beside it, [`why.md`](why.md) gives the reason for each rule, [`checks.md`](checks.md) the gate that enforces it, [`exemplars.md`](exemplars.md) worked examples in Orbit, and [`CHANGELOG.md`](CHANGELOG.md) what changed in each version.

## Rules

### Scope and size

- **R1.** The README is the project's front page. It MUST answer four questions: what the project is, why someone would use it, how to install it and reach a first result, and where to read more. Reference material MUST live in the docs and be linked: the full command list, configuration keys, architecture, troubleshooting and release history.
- **R2.** The README MUST be at most 150 lines and 1,200 words, counted on the source file. Content over the limit moves to a doc and leaves a link.

### Header

- **R3.** The README MUST open with a centered header block, in this order: the logo, a one-line tagline, the badge row. The logo links to the project's site, or to the repository when there is no site. Its alt text is the project name. It has a dark and a light variant when one mark does not read on both backgrounds. A project with no logo uses its name as a centered `<h1>` until it has one.
- **R4.** The badge row MUST hold two to five badges, with the current release version and the licence among them. Each badge MUST link to the source of what it shows. A badge SHOULD show a value its source computes (a version, a build status), not fixed text.
- **R5.** The first prose after the header MUST say what the project is, in at most two sentences that a newcomer can read without the project's own vocabulary. It comes before any demo.
- **R6.** A demo (an animated image or a video) is optional. Where there is one, there MUST be only one, it MUST show the real product, it sits after the description (§R5), and its alt text is one sentence.

### Body

- **R7.** Body sections MUST appear in this order. Quick start, learn more, contributing and licence are required; the others are optional.
  1. Why, or highlights: at most five bullets.
  2. How it works: one worked example.
  3. Quick start.
  4. Features.
  5. Learn more.
  6. Contributing.
  7. Licence.

  A section may take another name. A project may add a section between quick start and learn more when it carries content the docs cannot (§R9).
- **R8.** Quick start MUST give the prerequisites in one line, the install as one copyable code block, and the path to a first visible result in at most five steps. Other install routes and by-hand setup go in a collapsed `<details>` block or a linked doc.
- **R9.** A section MUST carry content of its own. A heading whose body only links to docs MUST be folded into learn more.
- **R10.** Learn more MUST be a list of links, each with a phrase saying what the reader finds there. It links the documentation home and the changelog, and the configuration reference and the architecture or design docs where they exist.
- **R11.** Contributing and licence MUST be the last two sections, at most three lines each, linking the contributing guide and the licence file. Where the repository has a security policy, contributing links it.

### Staying true

- **R12.** Every relative link, heading anchor and image path in the README MUST resolve, and CI MUST check it.
- **R13.** The README MUST NOT state a figure that changes as the project runs or releases (a count, a benchmark, a date, a version number in prose), unless a check regenerates it. This includes alt text.
- **R14.** A status a user must know before adopting (pre-1.0, experimental, unsupported platforms) MUST be stated once, in or directly under the description.

### Shared docs

- **R15.** Every Markdown document at the repository root and under `docs/` MUST open with YAML frontmatter carrying `type` and `summary`, where `summary` is one sentence. The root `README.md` is exempt (§R3 requires the header block first), and so are the root agent instruction files, which STD-11 governs.
- **R16.** `docs/INDEX.md` MUST be generated by a repository script from §R15 summaries except feature design folders; it MUST link `docs/design/FEATURES.md` once instead. CI MUST check the generated output. The index is a catalogue for maintainers and agents, and a reader begins at the start page (§R31).
- **R17.** Every relative link and heading anchor in a document §R15 covers MUST resolve, and CI MUST check it.
- **R27.** In the constellation canon under `docs/standards/`, each Markdown paragraph, list item and table row MUST occupy one source line; prose MUST NOT be hard-wrapped at a column. Line breaks within a block are permitted where Markdown gives them meaning, including fenced code blocks, deliberate hard breaks, nested list items and YAML front matter; table rows remain separate lines.
- **R29.** Every project document that carries YAML frontmatter MUST carry `created_date` and `updated_date`, both formatted as `YYYY-MM-DD`. `created_date` MUST record the document's creation date and MUST NOT change on subsequent edits. `updated_date` MUST record the date of the latest content edit. Further edits on the same day leave that date unchanged. Legacy `created`, `updated` and `last_updated` keys MUST NOT be used.
- **R30.** Where a document records when its commands, procedures or claims were last checked against the live system or code, that date MUST be kept in `last_validated` (`YYYY-MM-DD`), separate from `updated_date`, so prose edits do not claim re-validation.

### Finding a page

- **R31.** `docs/README.md` MUST be the start page: a map of the project's subjects, with links to the pages about each. A subject is something a reader works with, such as tasks or hosts. It is never a kind of page, such as guides or runbooks.
- **R32.** A folder under `docs/` with three or more guides MUST have a `README.md` that lists them by subject. Each guide gets one line, which says what the reader finds there.
- **R33.** The root README MUST link the start page, and so MUST the project's documentation website if it has one. Every guide MUST be within three links of the start page. The start page MUST link that website, and MUST keep its links to records under a heading that says they are for maintainers and agents.

### The page

- **R34.** A guide MUST name its reader and the question it answers, in the frontmatter keys `reader` and `question`. For example, `reader: an operator whose queue has stopped` and `question: why did it stop, and how do I restart it?`, or for a reference page `question: what can I set, and what does each key do?`
- **R35.** The first sentence of a guide, after its title, MUST answer its question. On a page that lists things, it MUST say what the page lists and for whom. A runbook opens as §R24 says, and the README answers right after its header (§R5).
- **R36.** A guide or a record longer than 1,200 words MUST have a contents list before its first section, with a link to each `##` section. A script writes a record's list, and a standard has its `INDEX.md` instead. A guide has no length limit.
- **R37.** A guide MUST put what most of its readers came for first. Rare cases, exceptions and background come after it, each under a heading that names it.

### The writing

- **R38.** A guide MUST explain or link each term its reader may not know, where the term first appears.
- **R39.** In a guide, a paragraph MUST be at most 80 words, a list item 60 and a table cell 40. Count the words a reader sees: leave out code blocks and the addresses of links.
- **R40.** Text over a cap MUST be split, or moved under a heading of its own. It MUST NOT be squeezed into fewer words to fit, and a fact MUST NOT be dropped to meet a cap.
- **R41.** In a guide, three or more cases that share a form MUST be a table, one case to a row. Examples are a cause and its effect, or a setting and its meaning. A case that does not fit a cell gets a heading of its own.
- **R42.** A new guide MUST meet §R34–R41. An edit to an existing guide MUST bring the page up to §R34–R36, and each paragraph, list item and cell it adds or changes up to §R37–R41. A fix to a spelling or a link is not an edit, and neither is one mechanical change across many pages, such as a rename.

### Changelog

- **R18.** A repository that ships releases MUST keep a `CHANGELOG.md` at its root that opens with an `## Unreleased` section, then one `## <version> - <YYYY-MM-DD>` section per release, newest first.
- **R19.** Breaking changes MUST sit under their own `### Breaking` heading in their release section, each as one line with a migration in the form `X -> do Y`.
- **R20.** `CHANGELOG.md` MUST be compiled at release time from merged work, and that same change MUST open a new, empty `## Unreleased` section above the release. No other task or change may add, remove or reword an entry. It MAY repair a heading or the order of the sections.

### Architecture

- **R21.** The root `ARCHITECTURE.md` MUST be a slim overview that defers to `docs/architecture/`: it holds the layering rules, the component dependency table and one link per component page (R23), and nothing per component beyond that. Module trees and other per-component detail MUST live in `docs/architecture/<component>.md`. A repository has one architecture map, the root file with the pages it links: no other file holds the layering rules or the dependency table. A gate that reads the architecture map reads it from where this rule puts it.
- **R22.** A script in the repository MUST enforce every edge in the component dependency table. A change that alters an edge MUST update the table in the same commit.
- **R23.** With more than one component, `docs/architecture/README.md` MUST give the end-to-end data flow and link one page per component. Each page `docs/architecture/<component>.md` MUST have the sections What it owns, Main modules, Dependencies and Entry points; it MUST describe the code as it is and link `docs/design` for intent.

### Runbooks

- **R24.** A runbook MUST cover one operator goal or one failure mode. It MUST open with at most two sentences, which say what it fixes or does and how to tell it is the right one, and then the first command. It MUST NOT carry a host inventory or a credential.
- **R28.** A runbook file (excluding templates such as `_template.md`) MUST be named `RB-<nn>-<slug>.md`, where `nn` is a two-digit sequence number that is never reused and `slug` is lowercase kebab-case. Its frontmatter `id` MUST equal the file name without `.md`.

### Contributing and security

- **R25.** A repository MUST have a `SECURITY.md` that gives private reporting, scope and known limits.
- **R26.** A repository MUST have a `CONTRIBUTING.md` that gives setup, the required checks, and how agents may be used.

## Applies to

`universal`: the root `README.md` and Markdown documents at the repository root and under `docs/` of any repository with users other than its author, excluding root agent instruction files, which STD-11 governs. Individual rules state their own applicability and exemptions.

§R31–R42 sort the pages under `docs/` into two kinds:

- A **guide** helps someone use, run or change the project as it is now. Runbooks, reference pages, and architecture and development pages are guides.
- A **record** keeps what was decided or what happened: a design document, a standard, a principle, an incident review or a lesson. Its words are never rewritten to meet these rules.

Any other page is neither: the start page, a folder's list, a generated or vendored file, and a page that agents load, which STD-11 governs.

## Deviations

An adopting repo that departs from a rule records a decision in its own design docs, citing `STD-09@<version> §Rn` and the reason. It never edits its vendored copy of this standard.
