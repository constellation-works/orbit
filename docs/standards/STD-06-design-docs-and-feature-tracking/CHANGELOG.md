# Changelog — STD-06 Design docs and feature tracking

Version history of [STD-06](STD-06.md). Adopting repos pin the `version:` in its frontmatter as `STD-06@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure, and the retired `1_scope.md` references now name the overview, design and decisions layout. No rule changed (ORB-29404).
- v1 (2026-10-25): initial, `status: draft` pending the owner's review. Distilled from Orbit's `docs/design/CONVENTIONS.md` and the feature board added in constellation-works/orbit#6242.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- v2 (2026-11-25): R4 frontmatter: `created_date` and `updated_date` (YYYY-MM-DD) replace `last_updated`; `last_validated`, where present, stays (scribe standard-10).
- v3 (2026-11-27): R15 (public design docs do not quote a person's chat words; approvals are recorded as facts naming role or owner, date, and decision; binds new and changed text only, review-only) (scribe standard-29)
- v4 (2026-11-27): Require the feature board at docs/design/FEATURES.md (scribe standard-30).
- v5 (2026-11-28): Replace the scope track with a common feature scaffold and migrate scope documents (scribe standard-31, scribe standard-32). Adopters' scope templates, board generators and conventions text retire with the track.
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **Editorial (2026-11-29, version unchanged):** lines that named the owner by name now say "the owner", so the canon names no person now that it is vendored into public repositories (canon design §14 step 8; chief, g-9, under canon-wording, ORB-30750).
- v6 (2026-12-08): R16 (each `4_decisions.md` entry names, on a `**Principles:**` line, the canon principles that decided it and any it traded off, as `CP-n`; binds new and changed entries; review-only) (ORB-33222)
