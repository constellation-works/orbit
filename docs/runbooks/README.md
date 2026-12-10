---
type: context
summary: Every Orbit runbook in one line, grouped by subject, for an operator or contributor who needs a procedure.
reader: "an operator or contributor looking for the runbook that fits their problem"
question: "which runbook do I need?"
tags: [docs, operations, runbooks]
---

# Runbooks by subject

This page lists every Orbit runbook, grouped by what it is about, so you can find the one that fits your problem. The generated [documentation index](../INDEX.md#runbooks) is the full catalogue, and [runbook conventions](./CONVENTIONS.md) says how to write one.

## Install, upgrade and set up

- [Upgrade Orbit safely](./RB-20-upgrades.md): install a new release, then review, apply and verify the workspace and store migrations.
- [Run Orbit on Windows through WSL2](./RB-23-windows-wsl2.md): set up Orbit in a WSL2 distribution and see what is not verified on Windows.
- [Set up the Linux sandbox](./RB-11-linux-sandbox.md): see how Bubblewrap onboarding works, which distributions qualify, and how to check readiness.
- [Onboard an executor](./RB-08-executor-onboarding.md): add and validate a CLI-agent or local-shell executor without changing anyone else's routing.

## Drains, runs and review

- [Set up and recover a single-owner distributed drain](./RB-07-distributed-drain.md): run followers that pull work while only the owner lands it.
- [Verify and recover claimed-review artifacts](./RB-03-claimed-review-artifacts.md): fix a follower's before-PR review when its artifacts do not reach the owner.
- [Recover stuck job runs](./RB-18-stuck-job-runs.md): inspect a stuck or held job run and pick the right recovery runbook.
- [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md): check agent subprocess liveness, read orphan reconciliation and worker exit evidence, and cancel a stuck run.
- [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md): resume an interrupted, failed, timed-out, or eligible held run from checkpoints, or replay from step zero.
- [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md): requeue a blocked or review task onto its published pull request after a failure handoff, escalation, or transient lock block.
- [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md): authorize explicit source repair or bounded rework on an open pull request from a kept inline failure, successful unmerged run, or held run.
- [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md): reconcile a stranded source-repair reservation and recover a cancelled, superseded, or footprint-held source repair.
- [Recover tasks held for a red base, provider, or forge](./RB-30-environment-and-provider-holds.md): handle tasks and deliveries held for a red base, provider failure, provider usage limit, or forge push refusal.
- [Recover tasks held for owner sign-off, blockers, or landing review](./RB-31-operator-decision-holds.md): resolve tasks held for owner sign-off, an implementer-declared blocker, or the landing review gate.
- [Recover an unwatched, conflicting, or red delivery pull request](./RB-32-unwatched-delivery-prs.md): adopt a dead delivery leaf and repair a conflicting or red pull request no live run is watching.
- [Settle or merge an orphaned delivery pull request](./RB-33-settle-merged-delivery-prs.md): settle a delivery pull request merged outside Orbit, auto-land a green pull request nobody is left to merge, and settle revoked or recovered claims.
- [Operate the review gate](./RB-16-review-gate.md): read review verdicts, findings and evidence holds, then decide how to resume a task.
- [Reclaim kept worktree output](./RB-24-worktree-reclaim.md): free rebuildable output from kept terminal run worktrees.

## State, backup and recovery

- [Back up and restore Orbit state](./RB-17-state-and-backup.md): back up and restore Orbit state safely, then look up where each piece lives.
- [Recover a corrupted database](./RB-06-database-recovery.md): restore, salvage or rebuild an Orbit SQLite database that fails its integrity check.
- [Publish Orbit tasks to a dedicated repository](./RB-19-task-publication.md): bind, publish, verify and recover a task-publication repository.

## Health, logs and history

- [Check Orbit health](./RB-10-health-checks.md): check the workspace, database, dashboard, log sink, job runs and routine clock.
- [Inspect the audit trail](./RB-01-audit-trail.md): query and read the history of invocations, runs, steps and activities.
- [Inspect and retain logs](./RB-12-logging.md): find, filter, rotate and keep Orbit process and sweep logs.
- [Evaluate a forecast cohort](./RB-09-forecast-accuracy.md): compare forecast errors and tell idle, partial and missing measurements apart.

## Build and test Orbit

- [Bound concurrent repository builds](./RB-02-build-budget.md): run Cargo builds inside the host-wide admission and job budget.
- [Share Rust dependency compilation across worktrees](./RB-05-compiler-cache.md): set up, check, tune or remove the opt-in host compiler cache, and compare two revisions with it off.
- [Run local Rust CodeQL](./RB-04-codeql-local.md): run CodeQL once per delivery for code-scanning and security changes.
- [Measure a perf task with the paired timing protocol](./RB-13-perf-timing-protocol.md): produce hard-timing evidence and attach it for review.
- [Soak-test dashboard memory](./RB-21-web-memory-soak.md): measure `orbit web serve` memory under dashboard polling on a large store.
- [Validate website changes in a job-run sandbox](./RB-22-website-validation.md): build, preview and check website changes with Playwright.

## Release

- [Run the full pre-release QA sweep](./RB-14-qa-full-sweep.md): mint, run and judge the complete QA sign-off before a release.
- [Release Orbit](./RB-15-release.md): cut and verify a release across plugins, Cargo, GitHub, Homebrew and npm.
