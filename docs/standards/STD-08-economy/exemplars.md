# Exemplars — STD-08 Economy

Worked examples of the rules in [STD-08](STD-08.md), as pointers into the Orbit codebase. Orbit is the example, not the audience: this file is optional reading, and useful only with an Orbit checkout.

Paths are relative to `codebases/orbit/`.

- R3, followed — `crates/orbit-core/src/app/notice/limit.rs` (`BRIEF_MAX_ITEMS`, `BRIEF_BODY_CHARS`): the notice brief quoted into agent prompts has a fixed item count and a per-item cap.
- R3, R6, followed — `crates/orbit-core/src/app/resident/step.rs` (`RESIDENT_BRIEF_CHECKPOINTS`, `RESIDENT_CHECKPOINT_NOTES_MAX_CHARS`): the resident brief takes a fixed number of checkpoints and caps each older checkpoint's notes (the unbounded lists of ORB-25099 are fixed).
- R5 — the `fields` projection on `orbit.task.show` and `orbit.task.update`.
- R7, counter-example — a `resident.checkpoint` task comment shown as raw JSON in `crates/orbit-web/assets/dashboard/js/task-comments.js` (ORB-25100).
- R10, followed — `crates/orbit-engine/src/context/dispatch_contract.rs#worktree_dispatch_message`: the `WorktreeIntegrity` step error is a plain-text display message, and the JSON diagnostic stays structured in `error_diagnostic` rather than interpolated into the message.
