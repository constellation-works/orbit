---
type: context
summary: Every Orbit runbook in one line, grouped by subject, for an operator or contributor who needs a procedure.
reader: "an operator or contributor looking for the runbook that fits their problem"
question: "which runbook do I need?"
tags: [docs, operations, runbooks]
created_date: 2026-12-09
---

# Runbooks by subject

This page lists every Orbit runbook, grouped by what it is about, so you can find the one that fits your problem. The generated [documentation index](../INDEX.md#runbooks) is the full catalogue, and [runbook conventions](./CONVENTIONS.md) says how to write one.

## Install, upgrade and set up

- [Upgrade Orbit safely](./RB-20-upgrades.md): install a new release, then review, apply and verify the workspace and store migrations.
- [Resolve an upgrade refusal or an interrupted update](./RB-45-upgrade-refusal-and-recovery.md): read why upgrade admission refused an update, finish one that stopped part-way, or install an older release.
- [Hand over running processes during a binary swap](./RB-46-binary-swap-handover.md): see what a swap does to agent steps, MCP servers, dashboards and drains, and probe admission first.
- [Deploy a release mirror or local candidate and reclaim old deployments](./RB-47-mirror-and-candidate-deploys.md): install from a mirror or a locally built commit, then remove the old deployments and backups it leaves.
- [Review migrations and recover version ledgers](./RB-48-version-ledgers-and-migrations.md): read the layout, store and task registry ledgers, apply pending migrations, and recover a registry marked version 6.
- [Run an older binary against a newer workspace](./RB-49-older-binary-newer-workspace.md): tell what an older `orbit` may still read or write, and what it refuses.
- [Look up what a schema migration changed](./RB-50-schema-migration-notes.md): look up what one schema migration, the lexical search migration or the context creation grants change.
- [Run Orbit on Windows through WSL2](./RB-23-windows-wsl2.md): set up Orbit in a WSL2 distribution and see what is not verified on Windows.
- [Set up the Linux sandbox](./RB-11-linux-sandbox.md): see how Bubblewrap onboarding works, which distributions qualify, and how to check readiness.
- [Onboard an executor](./RB-08-executor-onboarding.md): add and validate a CLI-agent or local-shell executor without changing anyone else's routing.

## Drains, runs and review

- [Set up and recover a single-owner distributed drain](./RB-07-distributed-drain.md): run followers that pull work while only the owner lands it.
- [Set up an owner and its followers for a distributed drain](./RB-35-distributed-drain-setup.md): keep one owner, register followers as replicas, probe the owner, verify the setup and roll it back.
- [Inspect hosts before changing a distributed drain](./RB-36-distributed-drain-inspection.md): check versions, roles, review crews and operating systems on every host, and read why the owner keeps a task off a follower.
- [Start and run a follower's pull drain](./RB-37-follower-drain.md): start a follower's pull drain and read what it claims, runs, hands back and settles.
- [Inspect and recover distributed drain claims](./RB-38-claim-recovery.md): recover a stuck claim, a refused claimed-run resume, a dead leaf and its pull request, or an interrupted review.
- [Let the owner land follower deliveries](./RB-39-owner-landing.md): land follower handoffs on the owner, and settle handed-off pull requests updated or merged outside Orbit.
- [Clean up leftover state and replica hosts](./RB-40-replica-cleanup.md): reconcile leftover epic and reservation state, retire the ship sweep, and garbage-collect replica worktrees and stores.
- [Keep a drain going with the standing drain keeper](./RB-41-standing-drain.md): read the recorded drain intent and let the opt-in keeper resubmit drains.
- [Verify and recover claimed-review artifacts](./RB-03-claimed-review-artifacts.md): fix a follower's before-PR review when its artifacts do not reach the owner.
- [Recover stuck job runs](./RB-18-stuck-job-runs.md): inspect a stuck or held job run and pick the right recovery runbook.
- [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md): check agent subprocess liveness, read orphan reconciliation and worker exit evidence, and cancel a stuck run.
- [Resume or replay a stopped run](./RB-26-resume-and-replay-runs.md): resume an interrupted, failed, timed-out, or eligible held run from checkpoints, or replay from step zero.
- [Requeue a blocked task onto its published candidate](./RB-27-requeue-published-candidate.md): requeue a blocked or review task onto its published pull request after a failure handoff, escalation, or transient lock block.
- [Repair or rework a published pull request](./RB-28-source-repair-published-pr.md): authorize explicit source repair or bounded rework on an open pull request from a kept inline failure, successful unmerged run, or held run.
- [Recover a stranded or cancelled source repair](./RB-29-source-repair-recovery.md): reconcile a stranded source-repair reservation and recover a cancelled, superseded, or footprint-held source repair.
- [Why the host refuses a source-repair recovery](./RB-51-source-repair-recovery-checks.md): read the refusal cases, and the checks the host runs before it adopts a published source-repair head.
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
- [Admissions held for a host shutdown or resource pressure](./RB-42-host-shutdown-and-pressure.md): let a host admit work again after a scheduled shutdown or reboot, or CPU, memory, disk I/O or filesystem pressure, held it.

## Build and test Orbit

- [Bound concurrent repository builds](./RB-02-build-budget.md): run Cargo builds inside the host-wide admission and job budget.
- [Share Rust dependency compilation across worktrees](./RB-05-compiler-cache.md): set up, check, tune or remove the opt-in host compiler cache, and compare two revisions with it off.
- [Run local Rust CodeQL](./RB-04-codeql-local.md): run the full suite once per release; run it before handoff for code-scanning or CodeQL repairs and CodeQL setup changes.
- [Measure a perf task with the paired timing protocol](./RB-13-perf-timing-protocol.md): produce hard-timing evidence and attach it for review.
- [Soak-test dashboard memory](./RB-21-web-memory-soak.md): measure `orbit web serve` memory under dashboard polling on a large store.
- [Validate website changes in a job-run sandbox](./RB-22-website-validation.md): build, preview and check website changes with Playwright.

## Release

- [Run the full pre-release QA sweep](./RB-14-qa-full-sweep.md): mint, run and judge the complete QA sign-off before a release.
- [Release Orbit](./RB-15-release.md): cut and verify a release across plugins, Cargo, GitHub, Homebrew and npm.
- [Release the desktop app](./RB-52-desktop-release.md): see which packages a release carries, retry their publication, verify a download, and set up Apple signing.
