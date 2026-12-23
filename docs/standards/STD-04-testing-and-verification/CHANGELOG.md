# Changelog — STD-04 Testing and verification

Version history of [STD-04](STD-04.md). Adopting repos pin the `version:` in its frontmatter as `STD-04@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **v7 (2026-12-18):** adds R33: a changed matcher, guard, exemption, normalizer or check is tested with its triggering input, a near variant and an unrelated input that keeps its outcome; R4 stands (F2026-12-003, FR-0136 from ORB-33319 rule B; ORB-38397) (ORB-23078, ORB-25157, ORB-25174, ORB-24278, ORB-24303, ORB-23342)
- **v6 (2026-12-15):** Select CI by complete change scope on pull requests and integration pushes, retaining documentation, policy and release checks (scribe standard-51).
- **v5 (2026-12-14):** Require platform-specific CI to bound stale work, retain exact release coverage and distinguish queue delay from runner time (F2026-12-028).
- **v4 (2026-12-14):** Require distinct coverage and cost evidence for test changes and report CI test time (F2026-12-027).
- **Editorial (2026-12-09, version unchanged):** R17 gate cell cites Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **Editorial (2026-12-09, version unchanged):** R24 gate cell cites Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **Editorial (2026-12-09, version unchanged):** R2 gate cell cites Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **v3 (2026-12-08):** Added R26 to R30 under Performance work from STD-15 v1 (canon-structure step 8, ORB-33295; owner approved). The five rules now bind all 12 adopters of STD-04. R26 moved verbatim from STD-15 §R3 (ORB-31416, ORB-31442).
  - R27 (performance claim provenance and noise control) moved verbatim from STD-15 §R4 (ORB-31171, ORB-31442).
  - R28 (measurement fixture plan and cleanup) moved verbatim from STD-15 §R6 (ORB-31442, ORB-31416).
  - R29 (confirm owner-certified design before optimization or measurement-method work) moved from the worker half of STD-15 §R2 (ORB-31419, ORB-31417, ORB-31171, ORB-31173).
  - R30 (measurement worker budget ceiling and overrun stop) moved from the worker half of STD-15 §R5 (ORB-31416, ORB-31442).
  - Retired STD-15 into STD-04@3 (§R26–§R30; R1 relocated to docs/standards/task-pilot.md; owner halves of R2 and R5 in .claude/skills/orchestration-session/SKILL.md) with forwarding map in canon.toml and last text preserved under docs/standards/retired/.
- **Editorial (2026-12-08, version unchanged):** Frontmatter `binds.tags` adds `performance` and `perf-review` so performance tasks bind `STD-04` ahead of the `STD-15` fold; editorial, version unchanged (ORB-33292).
- **Editorial (2026-12-06, version unchanged):** R1, R18, R22 and R23 identify the current review and cleanup references and the policy integration test. (ORB-33005).
- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure. No rule changed (ORB-29404).
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **v2 (2026-10-03):** added R23 (boundary-first testing: integration, golden and e2e by default, with unit tests admitted only for combinatorial logic, seam-driven interleavings or faults, unreachable security invariants, or platform behaviour), R24 (every golden diff is explained by its change) and R25 (retiring a unit test never drops the only guard of a security invariant or cited incident). `universal` now covers R1 to R25. Source: the owner's decision of 2026-10-03, the Orbit design pattern `docs/design-patterns/test_strategy.md` (constellation-works/orbit#3015) and the unit-test review behind ORB-13812 to ORB-13836.
- **Editorial (2026-09-26, version unchanged):** split into a directory. `STD-04.md` keeps the rules, *Applies to* and *Deviations*; *Why*, *Machine checks*, *Exemplars* and this changelog moved to `why.md`, `checks.md`, `exemplars.md` and `CHANGELOG.md`. No rule changed.
- v1 (2026-09-26): initial, sources ORB-13088.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **Editorial (2026-11-29, version unchanged):** lines that named the owner by name now say "the owner", so the canon names no person now that it is vendored into public repositories (canon design §14 step 8; chief, g-9, under canon-wording, ORB-30750).
- **Editorial (2026-12-09, version unchanged):** exemplar pointers and the known-deviation note cite Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd), and the link to the Rust test-layout rules (§R19 to §R21) points at STD-02's Rust rules page, where they have lived since the format-2 split. No rule changed (ORB-34370).
