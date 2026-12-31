# Inspect delivery repair without a handoff

## Review deliveries without a handoff

A dashboard ship, `orbit run ship` and an owner drain leaf all deliver through
`task_pr_pipeline` and behave the same. Without `--complete` or `--auto-fix`, the
leaf ends at `review` with its pull request open and no owner landing follows
(that runs only for a follower's handoff). Instead the leaf submits a detached
`task_pr_watch_pipeline` (step `watch`, activity `pr_checks_watch`), which records
one `landing_checks_observed` entry in the task history.

Its JSON note holds `state` (`passed`, `failed`, `conflicting`,
`blocked` or `pending`), `pr_number` and `head_sha`. A `failed` note adds
`failed_checks`, plus a `classification` and `detail` using the classes in the
[classification table](run-debugging-hosted-checks.md#interpret-the-classification-before-choosing-recovery).

A provider rate limit on the job listing read records classification `deferred`;
a non-throttle listing failure, or no deciding job after log reads, records
`inconclusive`. One unreadable non-throttle failed-job log does not void a
readable job's classification; a rate-limited failed-job log read records
`deferred` with the provider's reset evidence.

The watch retries authenticated transient CI failures under that same bounded
policy, then resumes observing. A status read lost to a transient provider
outage keeps it polling until its deadline; if the outage, a status read, or a
CI retry/deferred-read poll wait reaches deadline expiry while the task stays in
review, the watch records a `pending` note with `hold_reason` and no `head_sha`.

A permanent read failure (credentials, permission, not found) still fails the
watch at once.

To repair a red or conflicting pull request, use the dashboard's **Fix PR** or
an `--auto-fix` drain under [auto-fix
authorization](orchestration-auto-fix.md#auto-fix-authorization). Fix PR resumes
the succeeded leaf at its completion step under the leaf's own `completion`.

An `--auto-fix` drain pass does the same while the pull request still carries
the leaf's published head, or an Orbit-audited clean refresh of it; a head moved
any other way is listed as `publication_identity_changed` and left alone.

A watch that
ended without an entry (task left review, or the pull request merged or closed)
shows `recorded: false` and its `ended` reason in
`orbit run show <watch-run-id> --step watch --json`.

These outcomes describe existing owner landing, not new operator authority. For
completion-watcher repairs use [auto-fix authorization](orchestration-auto-fix.md#auto-fix-authorization);
its repair and single base-update limits stay separate. A **missing** protected
result uses that reference's narrowly proved HTTP-prerequisite infrastructure
rerun, not this failed-job classification.

Local required
validation failures use [red-base validation holds](../../orbit-setup/references/automation-built-in.md#built-in-re-checking-tasks-held-for-a-red-base),
not hosted landing waits. No diagnosis here authorizes manual requeue, a second
drain, weaker checks or a merge.

A stopped authorized owner landing with typed `waiting_gate` evidence resumes
automatically once a fresh observation confirms the gate cleared, subject to
fresh candidate and authority checks and provided no expired bounding persisted
base-update reservation (or unreadable reservation history) parks the pull
request.

The forge gates are `base_checks_pending`, `candidate_rerun_pending`,
`required_checks_pending`, `job_logs_unavailable` and
`forge_observation_unavailable`. The sixth gate, `task_held`
(`delivery_task_held`), waits for a fresh task read showing no hold.
Restore access if the read failed. For a claimed task, only the operator
can release a recorded hold from the owner shell with
`orbit task update <task-id> --release-hold` alone.

When a bounding persisted base-update reservation (such as `absent_emission`;
`base_inherited_refresh`, `inherited` and `auto_fix_landed` keep their own retry
rules) has passed its original absolute deadline, or when reservation history is
unreadable, the owner sweep skips waiting-gate retries regardless of which
`waiting_gate` the stop recorded.

With readable history, the sweep can still open a readback attempt to verify
and settle a pull request the forge reports merged past the expired
reservation’s head. Otherwise (unmerged, or merged at the unchanged
reserved head) the attempt and automatic retry budget stay intact; inspect the
pull request and reservation before explicit recovery with
`orbit task recover-claim`.

The owner counts the landing attempt number minus earlier attempts stopped
on `task_held`. Ordinary retries, including explicit retries, count toward
the automatic limit of three retries after the first counted attempt.
The sweep waits at least 60, 120 and 240 seconds after counted attempts
1, 2 and 3. A task hold spends no retry. Once clear, it can open a new
attempt on the next sweep without backoff, even at or beyond counted
attempt 4. The reservation guard still applies.

Use the operator [retry landing](orchestration-retry-landing.md#retry-a-stopped-owner-landing)
procedure for other stops and exhausted forge gates (never to
bypass an expired bounding reservation).
