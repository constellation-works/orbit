---
type: context
summary: "Disabled example and rollout checklist for scoped security review on the frozen delivery review path."
reader: "a workspace owner or maintainer evaluating scoped security review before enabling it in Orbit, Formation, or Scribe"
question: "how does scoped security review classify landed changes, prove coverage, and roll out without disrupting ordinary reviews or weekly checks?"
created_date: 2026-12-14
---

# Scoped security review on landed deliveries

`delivery-security-review.yaml` is a disabled example auto-task that uses the `scoped_security_review_v1` coverage class on Orbit's existing frozen delivery review path. Nothing runs until the workspace owner verifies behavior and overhead and explicitly installs and enables it.

## How it works alongside existing checks

- **Ordinary low-risk reviews (`delivery-code-review`)** keep `landed_code_review_v1` with batching and before-PR/light-delivery exclusions untouched.
- **Weekly security reviews (`security-review`)** keep their weekly cron cadence and full-tree boundary audit.
- **Independent Daybreak pass** remains completely separate and unaffected.
- **Scoped security review (`scoped_security_review_v1`)** runs as its own delivery consumer with its own monotonic `covered` cursor and `automation_coverage` receipts:
  - Classifies every landed delivery and manual/unattributed commit (`commit:<repo>:<branch>:<sha>`) from its verified `--no-renames` diff (capturing both old and new paths on renames).
  - Covers five named trust boundaries (`authority`, `secret_handling` including shipped procedures, `installers`, `command_execution`, `generated_context`), an explicit `low_risk` allowlist, and a fail-closed `unmapped` bucket.
  - Triggers immediately (`security_boundary_triggered` or `unmapped_security_change`) without waiting for `threshold`, `max_wait_minutes`, or the weekly slot.
  - Leaves pure low-risk changes at `low_risk_only` with zero minted security tasks.
  - Never excludes a delivery on ordinary before-PR code-review certificates or `skip-review` tags.
  - Refuses `skipped`, `failed`, `incomplete`, stale, or gap-carrying evidence so security coverage never advances without verified evidence.
  - Projects public-CI-safe status via `PublicSecurityStatus` (revisions, affected boundaries, aggregate counts, and coverage flag only — never private finding descriptions or undisclosed details).

## Coordinating evidence fields

The `security` object embedded in `automation-coverage.json` aligns with weekly security reviews and release-readiness coverage verification:

- `base` / `head`: exact `SourceRevision` (`commit` and `tree`) matching the frozen batch.
- `affected_boundaries`: host-classified union of touched boundaries across the batch.
- `boundary_evidence`: per-boundary `property`, `examined_paths`, `supporting_evidence`, and `status` (`verified`, `finding_filed`, or `gap`).
- `unresolved_gaps`: explicit gaps with `boundary`, `description`, and optional `follow_up_owner`.
- `decision`: `clean` or `findings_recorded` (advances coverage when all checks pass); `incomplete`, `skipped`, or `failed` (refused; coverage stays owed).
- `follow_up_owners`: private task IDs or owner handles for recorded findings.
- `commit_coverage`: per-commit traceability (`commit`, `delivery`, `risk`, `boundaries`, `unattributed`).

## Rollout checklist for Formation and Scribe

1. Extend `schedule.deliveries_landed.security_policy` with any repository-specific boundary or low-risk path globs (built-in trust boundaries always take precedence over `low_risk_paths`).
2. Rehearse in a disposable workspace with a clean test branch and no production task target. Enable the test definition with `orbit auto-task toggle delivery-security-review on`, then let one ordinary scheduled pass run before adding test commits. That first enabled pass records the current branch head as the baseline; it does not classify earlier commits. Confirm the baseline in `orbit auto-task show delivery-security-review --json`. A preview cannot establish a missing baseline: it reports `would_baseline` instead of observing commits.
3. Pause the test workspace's scheduler while leaving the definition enabled. Preview a low-risk-only range first: after the baseline, add a low-risk control commit (for example, an edit to a low-risk path) and run `orbit auto-task show delivery-security-review --preview --json`. With the definition enabled and a baseline present, preview observes and classifies without persisting a checkpoint or admitting tasks. Confirm `automation.reason` is `low_risk_only`, `automation.state.active` is `null` (no task admitted), and the control's entry in `automation.state.risk_classifications` has `risk` `low_risk`.
   Then add the higher-risk commits (each of the 5 boundaries, shipped procedures, renames, manual commits, and an unmapped path) and preview again. `automation.reason` is one aggregate for the whole pending range: it reports the highest risk present, so a boundary commit gives `security_boundary_triggered` even with the control in the same range, and boundary outranks unmapped. An unmapped path with no boundary gives `unmapped_security_change`. The aggregate does not replace the per-delivery classifications: the control stays `low_risk`, and each boundary or unmapped commit keeps its own entry in `risk_classifications`, with `risk` `trust_boundary` or `unmapped`. Review those per-delivery entries to confirm each commit's classification, and measure observation overhead.
4. After the rehearsal, install the reviewed definition in the intended workspace and enable it with `orbit auto-task toggle delivery-security-review on`.
5. Keep `delivery-code-review`, weekly `security-review`, and the independent Daybreak pass enabled on their own schedules.
