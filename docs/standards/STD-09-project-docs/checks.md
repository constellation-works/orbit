# Machine checks — STD-09 project docs

The gate that enforces each rule in [STD-09](STD-09.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only.

| Rule | Gate |
|---|---|
| R1 | review-only. |
| R2 | A CI step that fails when `wc -l README.md` exceeds 150 or `wc -w README.md` exceeds 1,200. Orbit: `scripts/docs/check-doc-links.py` in `scripts/ci/ci-guardrails.sh`. |
| R3 | review-only. |
| R4 | review-only. |
| R5 | review-only. |
| R6 | review-only. |
| R7 | review-only. |
| R8 | review-only; the commands themselves are covered by STD-04 §R14. |
| R9 | review-only. |
| R10 | review-only. |
| R11 | review-only. |
| R12 | A CI link check over `README.md` that resolves relative paths, heading anchors and image sources, including those in HTML attributes. Orbit: `scripts/docs/check-doc-links.py` in `scripts/ci/ci-guardrails.sh` covers Markdown links, anchors, and relative HTML `src`, `srcset` and `href`. |
| R13 | review-only. |
| R14 | review-only. |
| R15 | review-only |
| R16 | Review the generated index for the feature board link and excluded feature design folders; CI checks regeneration. |
| R17 | CI: link and anchor check over root and docs/ Markdown |
| R18 | review-only |
| R19 | review-only |
| R20 | review-only |
| R21 | review-only |
| R22 | CI: the edge script |
| R23 | review-only |
| R24 | review-only |
| R25 | review-only |
| R26 | review-only |
| R27 | Canon lint (`line_wrapped`) in `.orbit-plugin/lib/standards/canon.py`, run by `standards.status` and `standards.amend`. |
| R28 | review-only. Optionally, a CI check over `docs/runbooks/` verifies each non-template file matches `^RB-[0-9]{2}-[a-z0-9-]+\.md$` and its frontmatter `id` matches the filename stem. |
| R29 | review-only. Optionally, a CI frontmatter lint checks that every frontmatter block carries `created_date` and `updated_date` matching `^[0-9]{4}-[0-9]{2}-[0-9]{2}$` and rejects `created`, `updated` and `last_updated`. |
| R30 | review-only. A frontmatter lint MAY validate `last_validated` as `YYYY-MM-DD` when present. |
| R31 | `checks/project-docs.py`: the start page exists and links a page. Review: its groups are subjects. |
| R32 | `checks/project-docs.py`: each such folder's `README.md` links all its guides. Review: the grouping. |
| R33 | `checks/project-docs.py`: the root README links the start page, and every guide is within three links of it. Review: the website's links, and the heading over the records. |
| R34 | `checks/project-docs.py`: both keys are present. Review: the reader is a person in a situation, and not just "users". |
| R35 | `checks/project-docs.py`: there is text before the first `##`. Review: its first sentence answers the question. |
| R36 | `checks/project-docs.py` counts words as `wc -w` does, and compares the list with the headings. Run by hand, `scripts/write-contents.py <repository>` writes each record's list. |
| R37 | review-only. Read as the page's `reader`, looking for the answer to its `question`, or use a cold read (below). |
| R38 | review-only. Read as the page's `reader`, and list the terms they could not explain, or use a cold read (below). |
| R39 | `checks/project-docs.py` counts words, and lists a page once, at the block furthest over its cap. |
| R40 | review-only. Compare the words per sentence before and after, since squeezing raises it. |
| R41 | review-only. Look for a run of sentences or list items that each give a case and what happens. |
| R42 | review-only. Compare the change with §R34–R41. `checks/project-docs.py` warns about every page, whoever touched it. |

`checks/project-docs.py` is vendored with this standard, and `docs/standards/check.sh` runs it. It fails nothing, and prints one line for each rule it has warnings on. Run it with `--list` to see the pages.

**A cold read** is an option for review, and nobody has tried it. A cheap model gets only the page and its `question`. If it cannot answer, or needs a term the page never explains, the page fails.
