# Changelog — STD-01 CLI surface

Version history of [STD-01](STD-01.md). Adopting repos pin the `version:` in its frontmatter as `STD-01@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **Editorial (2026-12-08, version unchanged):** R3 exemplar now points to the current repeatable-option handling in `codebases/orbit/crates/orbit-cli/src/command/operation/args.rs` (`ParamType::StringList` uses `ArgAction::Append` with a value delimiter), replacing the removed `command/task/flow.rs` pointer. No rule changed (ORB-33790).
- **Editorial (2026-12-05, version unchanged):** exemplar pointers corrected to current Orbit source: the repeatable `--tag` line, the closed-stdin remedy, the remote MCP root refusal, the retired-field hint in `OperationSpec::parse_input_fields`, the global `--format` list (now with `plain`), the output table and sink paths under `output/common/`, and mode-aware usage errors. No rule changed (ORB-33004).
- **Editorial (2026-12-03, version unchanged):** exemplar pointers into Orbit repointed to the paths and symbols that resolve at Orbit `agent-main` after its architecture restructure. No rule changed (ORB-29404).
- **v6 (2026-11-29):** R37: optional columns drop in the order the command declares for them, the rightmost first among columns with the same order, instead of always from the right, matching the shared cw-cli kit (scribe standard-36).
- **Editorial (2026-11-29, version unchanged):** Frontmatter `binds` set to the values the owner approved (ORB-29717, from ORB-29563's proposed diff); editorial, version unchanged.
- **v5 (2026-11-29):** Add R37: a human table fits the terminal width with fixed and flexible columns, optional columns dropped from the right and named on stderr, and no cut of a fixed cell (scribe standard-33).
  - Add R38: a human view prints one short UTC time form across the CLI, and the full RFC 3339 stamp stays in machine output (scribe standard-33).
- **v4 (2026-11-25):** Clarify command grammar for top-level cross-resource and tool-wide verbs (scribe standard-5).
- **v3 (2026-11-25):** v3 (2026-11-24): R25 also covers environment variables and configuration keys. Each environment variable a program reads is one documented constant, the environment is read only through those constants, and the usage doc's table is generated from that list (scribe standard-17, ORB-28029).
- **Editorial (2026-09-26, version unchanged):** split into a directory. `STD-01.md` keeps the rules, *Applies to* and *Deviations*; *Why*, *Machine checks*, *Exemplars* and this changelog moved to `why.md`, `checks.md`, `exemplars.md` and `CHANGELOG.md`. No rule changed.
- **v2 (2026-09-26):**
  - Added:
    - R26: argument ids never shadow a global argument, as a clap note (C1).
    - R27: EOF at a prompt is an error, SHOULD (C4).
    - R28: overrides are honored on every path or rejected (T1).
    - R29: caller input is never silently dropped or coerced (T3).
    - R30: success means the effect happened and names its target (C3).
    - R31: read-only commands never write (T16).
    - R32: identifiers round-trip (C2).
    - R33: no hidden filters, and filters apply before the limit (C7).
    - R34: truncation is explicit in the payload (T12).
    - R35: flag and config-key deprecation window (C5).
    - R36: advertise only what a runtime path implements (A3).
    - A new "Inputs and effects" cluster.
  - Clarified:
    - R3 and R35: renaming or removing a flag is explicitly a breaking change.
    - R3 and R7: `--json` is the one sanctioned shorthand for `--format json`, and a conflicting pair is a usage error checked after parse.
    - R10: a top-level shape change is breaking.
    - R15 and R17: the width comes from the one resolver, no width means no truncation, `COLUMNS`-only is compliant, and clap is built without `color`/`wrap_help`.
    - R16: it governs list-shaped output, a `show` detail view MAY be key-value, and an empty list is `[]` under `--json` and nothing under NDJSON.
    - R19: a usage error may be multi-line and plain when the mode cannot yet be resolved; pre-scanning the raw arguments is how to get JSON usage errors.
  - Editorial: `###` cluster headings, the shared "Applies to" form, and deviation examples using `STD-01@<version>`.
  - Sources: ORB-13088 (candidate disposition), ORB-13117 (template-author feedback), ORB-13118 (skill-author feedback).
- **v1 (2026-09-26):** initial publication, R1–R25.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **Editorial (2026-12-09, version unchanged):** the Orbit-instance cells and exemplar pointers cite Orbit's `check-terminal-state-guard.sh` and `check-goldens.sh` (and `ci-guardrails.sh`) at the folders they have had since orbit#13718 (7b5cdf5dcd). No rule changed (ORB-34370).
