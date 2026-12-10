---
title: "Proposal: docs a person can navigate and read"
owner: claude
last_updated: 2026-12-10
last_validated: 2026-12-10
type: reference
summary: "Advice, not adopted: a path from the README to one page, who each kind of doc is for, what a script can check about writing and what it cannot, and where the rules would live."
---

# Proposal: docs a person can navigate and read

Advice for the operator. Nothing here is adopted or filed. The sample that goes with it is
[sample-crew-pools.md](./sample-crew-pools.md).

- [What is wrong today](#what-is-wrong-today)
- [The path](#the-path)
- [Can instruction fix the writing](#can-instruction-fix-the-writing)
- [What the sample shows](#what-the-sample-shows)
- [Where it lives, and in what order](#where-it-lives-and-in-what-order)
- [Not checked](#not-checked)

## What is wrong today

Measured on `agent-main`, 2026-12-10.

| Finding | Number |
|---|---|
| Pages under `docs/` | 561. Design records are 376, vendored standards 71 |
| Pages written for a user | About 41: 16 config pages and 25 runbooks |
| Guides for a newcomer | 43 pages, on the website, not under `docs/` |
| Links from `docs/INDEX.md` to the website | 0 |
| Pages over 400 lines, outside standards | 77. Six open with a contents list |
| Longest pages | 3,152, 2,991, 2,871 and 2,397 lines |

The suspicion is right, with one addition. Guides and records are mixed, and the records
outnumber the guides nine to one. But Orbit does have a newcomer's path. It is on the
website, and the README points there. A person who opens `docs/` in the repository instead
lands on an index that starts with principles and lessons and never mentions it.

The index is grouped by kind of document. Its "Guides" table has two rows. Orbit does not
adopt STD-09 today; the index comes from Orbit's own script.

## The path

Three levels. Each is one screen.

| Level | Page | Shows |
|---|---|---|
| 0 | `README.md` | What Orbit is, install, a first task, one link: "Docs" |
| 1 | A start page, new: a README in `docs/` | Three doors by reader, then a map by subject |
| 2 | A folder's `README.md` | Every page in the folder with one line each |
| 3 | The page | One-sentence answer, a contents list if long, then sections |

The subject map on level 1 is the missing piece. One row for each subject: tasks, crews,
drains, review, sandbox, dashboard, hosts, plugins. Four columns.

| Column | Reader | Kind of page |
|---|---|---|
| Learn | A newcomer | Concept and how-to pages on the website |
| Set up | A user with a key to look up | `docs/config/` |
| Fix | An operator with a failure | `docs/runbooks/` |
| Why | A maintainer or an agent changing it | `docs/design/`, `docs/principles/` |

Someone who wants drains then has a row to read across. The design records stay where they
are. They are reachable from the last column only, and no newcomer meets them by accident.
`docs/INDEX.md` stays as the generated catalogue of everything.

## Can instruction fix the writing

Mostly yes. The evidence is in the repository. Agents wrote most of both sets below: 1,054 of
the 1,144 commits to the website pages carry an agent co-author line.

| Pages | Median paragraph | Longest tenth start at |
|---|---|---|
| Website concepts and getting started | 20 to 23 words | 42 to 44 words |
| `docs/config/` | 61 words | 176 words |
| `docs/runbooks/` | 50 words | 141 words |

The website pages had a named reader. The config pages have none, and they grow by
accretion: each code change adds its edge case to the nearest bullet, and nobody owns the
shape of the page. So instruction works when it names the reader and gives detail a place to
go.

**A script can check these.** Warn first, refuse later.

- A contents list on any page over 150 lines.
- Words in a paragraph (80), a list item (60) and a table cell (40).
- A one-sentence answer before the first heading.
- Every page listed in its folder's README, and reachable from the start page in three
  links.

**A script cannot check these.** Whether the page leads with what the reader came for,
whether a term is defined before it is used, and whether the order is the reader's order.

For those, two things. Each human-facing page states its reader and the question it answers
in its frontmatter, and review tests the page against that question. And a cold read: a
cheap model is given the page alone and the question, answers it, and lists the terms it
could not resolve. The original of the sample uses "the default chain" and never says what
it is. A cold read finds that. A word count does not.

**The trap.** A cap on a page's length is met by denser text, which is what STD-12 says
about a cap on function length. So no cap on page length. A paragraph over its cap is split
or moved under a "Details" heading, never compressed. The script also reports words in a
sentence, so a rewrite that shortens paragraphs by packing sentences shows up.

## What the sample shows

The sample rewrites the section the README links to twice.

| | Original | Sample |
|---|---|---|
| Words | 2,256 | 2,986 |
| Headings | 6 | 23 |
| Median paragraph or list item | 61 words | 17 words |
| Longest | 251 words | 57 words |
| Words in a sentence | 19.9 | 13.9 |

The readable version is a third longer. No fact was dropped on purpose; each moved under a
heading that names it. The first screen answers the question the README asked. The rest is
reference a reader can skip.

## Where it lives, and in what order

| Rule | Home |
|---|---|
| The path, the subject map, the contents list, the size limits, the reader field | An amendment to STD-09, which Orbit then adopts |
| How to write for a person, with one before-and-after | A short author guide, linked from `AGENTS.md`. Examples teach this better than rules |
| The checks | One script, in the gate that already checks the doc index |

Order, each step useful alone:

1. The start page with the subject map. One page, and the largest gain.
2. The script in warn mode. Generate the contents list for all 77 long pages; that needs no
   rewriting.
3. Rewrite the 16 config pages, then the 13 runbooks over 400 lines. Split the longest
   runbooks by failure.
4. A page that is edited must meet the limits from then on.
5. Amend STD-09 from what the Orbit trial showed, then the other repositories.

Leave the design records, the standards and the incident reviews as they are, apart from the
generated contents list. Agents and maintainers read them, and rewriting 376 records buys a
newcomer nothing.

## Not checked

- The sample was not reviewed against the code, only against the original section.
- No cold read was run. It is proposed, not tried.
- The numbers count words between blank lines. Hard-wrapped and unwrapped pages are counted
  the same way, but tables and code are left out of the paragraph figures.
- The website pages were measured, not read in full for accuracy or gaps.
- The other repositories were not measured.
