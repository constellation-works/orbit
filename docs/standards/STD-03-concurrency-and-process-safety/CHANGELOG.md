# Changelog — STD-03 Concurrency and process safety

Version history of [STD-03](STD-03.md). Adopting repos pin the `version:` in its frontmatter as `STD-03@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **Editorial (2026-12-23, version unchanged):** R8 exemplar points to `crates/orbit-store/src/driver/file/task_bundle/bundle_io/commit/guard.rs#PendingWriteGuard`, where the single-store write guard moved from `bundle_io/commit.rs` when Orbit split that file (ORB-41252). No rule changed (ORB-41276).
- **Editorial (2026-12-16, version unchanged):** R31 exemplars point to `crates/orbit-mcp/src/federated/probe/session/rpc.rs#LostAnswer` and `crates/orbit-mcp/src/federated/host/surface.rs#delivery_unreachable`, where Orbit's federated probe session and host modules are split. No rule changed (ORB-37628).
- **v3 (2026-12-08):** Added R33 (no legacy support before the first release) and R34 (legacy duties start with the first release tag), folded unchanged from STD-14 v1 §R1–§R2 (canon-structure step 8, ORB-33291; owner approved). The two rules now bind the 11 STD-03 adopters that did not adopt STD-14 (ORB-28767, standard-24).
  - R34 (legacy duties start with the first release tag) moved from STD-14 §R2 (standard-24, ORB-28767).
  - Retired STD-14 into STD-03@3 (§R33–§R34) with forwarding map in canon.toml and last text preserved under docs/standards/retired/.
- **Editorial (2026-12-08, version unchanged):** R5 exemplar points to `crates/orbit-store/src/driver/file/yaml.rs#write_yaml_durable_with`, where the durable YAML writer moved from `crates/orbit-store/src/fs/yaml.rs`. No rule changed (ORB-33790).
- **Editorial (2026-12-06, version unchanged):** R3, R8 and R9 exemplars point to `boundary/section.rs` and `boundary/commit.rs`, where Orbit's task commit boundary moved from the retired `boundary/coordination/` (ORB-33086).
- **Editorial (2026-12-06, version unchanged):** R25 points to the managed-asset retirement helper’s definition. (ORB-33005).
- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure (including the R-line citations in `why.md`). No rule changed (ORB-29404).
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **Editorial (2026-11-23, version unchanged):** Orbit split `docs/LESSONS.md` into one file per lesson (constellation-works/orbit#10854): the R17 and R21 Why entries and the R21 exemplar now cite `docs/lessons/L03-september-2026-test-fixture-fork-storm.md`.
- **Editorial (2026-09-26, version unchanged):** split into a directory. `STD-03.md` keeps the rules, *Applies to* and *Deviations*; *Why*, *Machine checks*, *Exemplars* and this changelog moved to `why.md`, `checks.md`, `exemplars.md` and `CHANGELOG.md`. No rule changed.
- **v2 (2026-09-26, ORB-13127).** Folded in the accepted candidates from the ORB-13088 tacit extraction (disposition recorded on ORB-13088). Every rule number from v1 keeps its meaning.
  - Added R23 (append-only migrations, P2), R24 (grandfather or migrate on stricter validation, C6), R25 (SHOULD: reconcile shipped defaults by provenance, P6) and R26 (SHOULD: fixes reach existing installs and running processes, P7) to the renamed "Version skew and state evolution" cluster.
  - Added R27 (pin moving references once, K1) and R28 (guards trigger on actual interference, T17) in the new "Moving inputs and integrity guards" cluster.
  - Added R29 (positive proof of ownership before destruction, T4) and R30 (failure paths preserve completed work, P1) in the new "Destructive operations and recovery" cluster.
  - Added R31 (lost reply after dispatch is outcome unknown; no TTL reclaim, K4) and R32 (fetch before judging, compare-and-set pushes, pinned merges, K6) in the new "Distributed and remote effects" cluster.
  - Extended R1 (no lock or transaction across slow work; blocking calls off async threads, K2), R5 (one shared write helper; multi-file records staged and renamed, T11), R6 (read-modify-write under the owning lock or compare-and-set, T11), R10 (declare a change incompatible when in doubt, P2), R14 (process identity is PID plus start identity; an unanswerable probe is unknown, K5), R15 (bound captured text passed onward, K3) and R22 (in-process deadlines on every wait; idle deadlines for streams, K3).
  - Filled T10 gaps: R12 now decides survival by probing the group, with an unanswerable probe counted as survival; R13 now requires reporting the child's real termination. Added T10's uncited evidence to the Why entries for R16 and R19.
  - Clarified R7: the holder record is advisory and can be briefly stale. Added a note to the R6 Why that Rust std `File::lock` and `File::try_lock` (stable since 1.89) meet R6 without a crate (from the ORB-13117 template review).
  - "Applies to" is now a bullet list of tags with rule scope, deviation examples cite `STD-03@2 §Rn`, and `related` adds STD-01, STD-04 and STD-05.
- **v1 (2026-09-26).** First publication: R1 to R22.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **Editorial (2026-11-27, version unchanged):** R29's orphan-store exemplar points at `crates/orbit-core/src/app/doctor/task.rs`, where the Doctor check moved. No rule changed (ORB-29360).
- **Editorial (2026-11-27, version unchanged):** R26's convergence exemplar points at `crates/orbit-core/src/app/update/converge.rs`, where it moved. No rule changed (ORB-29383).
- **Editorial (2026-11-29, version unchanged):** `why.md` links the fork-storm runbook RB-12 by its constellation URL, so the link resolves in a vendored copy, where `../../runbooks/` is the adopting repository's own runbooks. No rule changed.
