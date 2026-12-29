# Changelog — STD-05 Security boundaries

Version history of [STD-05](STD-05.md). Adopting repos pin the `version:` in its frontmatter as `STD-05@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **Editorial (2026-12-09, version unchanged):** R24 gate cell cites Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure. No rule changed (ORB-29404).
- **Editorial (2026-11-11, version unchanged):** repointed exemplars that had moved in Orbit (R2, R3, R4, R5, R7, R8, R9, R13, R14, R21, R22): split modules (`authorization/`, `fs/io/`, `storage/sqlite/`, `artifact_redaction/`, `redaction/`), plugin host code now in `orbit-runtime`, the R2 test retired in favour of the `self_reported_actor` type's module doc, and R9's state-directory check now in `orbit-cmd`. No rule changed. ORB-24166.
- **Editorial (2026-09-26, version unchanged):** split into a directory. `STD-05.md` keeps the rules, *Applies to* and *Deviations*; *Why*, *Machine checks*, *Exemplars* and this changelog moved to `why.md`, `checks.md`, `exemplars.md` and `CHANGELOG.md`. No rule changed.
- **v1** (2026-09-26): first publication. R1 to R25 from tacit-extraction candidates T14, S1 to S7 and P5 (ORB-13088 disposition), plus R15 and R20 from Orbit's positioning non-negotiables. ORB-13129.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **Editorial (2026-11-27, version unchanged):** R9's state-directory exemplar points at `crates/orbit-core/src/app/doctor/permission.rs`, where the Doctor check and repair moved. No rule changed (ORB-29360).
- **Editorial (2026-11-28, version unchanged):** the R10, R13, R15 and R20 exemplars and rationale cite Orbit's `docs/principles/positioning.md` and `docs/principles/data-handling.md`, where `docs/POSITIONING.md` and `docs/DATA_HANDLING.md` moved (ORB-29310). Headings unchanged. No rule changed (ORB-29317).
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **Editorial (2026-11-29, version unchanged):** the R10, R13, R15 and R20 rationale and exemplars cite Orbit's renumbered principles pages, `docs/principles/01-positioning.md` and `02-data-handling.md` (orbit#12149).
- **Editorial (2026-12-09, version unchanged):** the R24 exemplar cites Orbit's `check-dashboard-vendor.py` at its folder since orbit#13718 (7b5cdf5dcd). No rule changed (ORB-34370).
- **v2 (2026-12-14):** Require evidence for changed trust boundaries (ORB-37207)
  - Preserve trust boundaries across sessions (ORB-37210)
  - Keep untrusted values out of shell syntax (ORB-37210)
  - Authenticate updates before execution (ORB-37209)
  - Feed missed defects back into review and testing (ORB-37206)
- **v3 (2026-12-15):** Require regression coverage for every confirmed security defect and standards review for moderate or higher severity, recurring or cross-project issues.
- **v4 (2026-12-17):** R21 names what the approved digest covers (every file staged or loaded with the approved one, and a user-writable interpreter or loader) and requires the operation to use the verified bytes, never a fresh read of the source. Its check adds an interpreter-swap test and a source-change-after-verification test.
- **v5 (2026-12-28):** Limit the identifier safeguard to credential shape rules and mask live secret values even inside longer words (R14).
