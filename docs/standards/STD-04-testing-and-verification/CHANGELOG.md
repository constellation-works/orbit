# Changelog — STD-04 Testing and verification

Version history of [STD-04](STD-04.md). Adopting repos pin the `version:` in its frontmatter as `STD-04@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **Editorial (2026-12-06, version unchanged):** R1, R18, R22 and R23 identify the current review and cleanup references and the policy integration test. (ORB-33005).
- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure. No rule changed (ORB-29404).
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **v2 (2026-10-03):** added R23 (boundary-first testing: integration, golden and e2e by default, with unit tests admitted only for combinatorial logic, seam-driven interleavings or faults, unreachable security invariants, or platform behaviour), R24 (every golden diff is explained by its change) and R25 (retiring a unit test never drops the only guard of a security invariant or cited incident). `universal` now covers R1 to R25. Source: the owner's decision of 2026-10-03, the Orbit design pattern `docs/design-patterns/test_strategy.md` (constellation-works/orbit#3015) and the unit-test review behind ORB-13812 to ORB-13836.
- **Editorial (2026-09-26, version unchanged):** split into a directory. `STD-04.md` keeps the rules, *Applies to* and *Deviations*; *Why*, *Machine checks*, *Exemplars* and this changelog moved to `why.md`, `checks.md`, `exemplars.md` and `CHANGELOG.md`. No rule changed.
- v1 (2026-09-26): initial, sources ORB-13088.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **Editorial (2026-11-29, version unchanged):** lines that named the owner by name now say "the owner", so the canon names no person now that it is vendored into public repositories (canon design §14 step 8; chief, g-9, under canon-wording, ORB-30750).
