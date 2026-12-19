---
title: Host Job Identity — Design
owner: daniel
created_date: 2026-12-13
updated_date: 2026-12-19
status: Deprecated
feature: host-job-identity
doc_role: design
type: design
summary: "Proposed host grants, Linux admission, notice attribution, and limits for unattended jobs."
tags: [host-job-identity]
related_features: [fleet-notices, granted-tools]
---

# Host Job Identity — Design

This proposal, the deliverable of [ORB-33904], covers a local job calling the Orbit owner on the same Linux host. The scribe relay is the first consumer. It needs `orbit notice post` for an outage and `orbit notice close` for recovery. Those calls are refused as `capability_denied` ([ORB-33887]) because the operation requires an agent, operator or runner capability and the unidentified caller holds none. The relay currently asks for a global incident and runs under the owner account, so the design preserves the incident's visibility and requires moving the unit to a dedicated service account.

## 1. Host grants

The Orbit owner installs a separate host policy outside workspace config. The broker reads it from a fixed owner-controlled location with owner-only modes and refuses symlinks and unsafe ownership or permissions. The policy maps a unique job name to a dedicated numeric UID, an approved deployment digest, explicit operation grants, and resource scopes. An illustrative entry follows.

```toml
[host_jobs.scribe-relay]
uid = 971
deployment_sha256 = "<approved deployment digest>"
workspace_id = "<constellation workspace ID>"
operations = ["orbit.notice.post", "orbit.notice.close"]
notice_kind = "incident"
notice_scope = "global"
notice_key = "scribe-relay-down"
```

Every job starts with an empty grant. Only operations explicitly declared eligible for host jobs in the existing governed-operation catalog may appear in policy. The first slice makes the two notice writes eligible, with distinct grants for each. Reject duplicate names or UIDs, shared or privileged accounts, unknown operations, broad role grants, wildcards, and workspace bindings this host does not own. The workspace field binds the owner-side workspace identity. Here `global` sets the visibility of that workspace's one incident. Writes remain scoped to its home workspace. Global visibility requires an explicit scope in the grant.

## 2. Local admission and revocation

1. The host provisions a static, non-login UID per job and a system-managed service that uses it exclusively. A host-controlled deployment verifies a manifest digest covering the job code, job-supplied executable dependencies and the launch definition. The service runs the verified release from paths the job cannot modify. The grant is active only when the installed release and approved digest match. The broker trusts the host's deployment record and protected paths for this binding.
2. The CLI sends one bounded, framed request to a host-managed Unix stream socket at a protected filesystem path. The broker reads the kernel-supplied peer UID with `SO_PEERCRED` and uses it to find the currently active grant. A name or UID from argv, environment or the payload cannot establish identity. Unknown UIDs, unavailable credentials, invalid framing, and inactive grants fail closed. [Linux `unix(7)`](https://man7.org/linux/man-pages/man7/unix.7.html#Socket_options)
3. The broker constructs a trusted `HostJob` caller for the common authorization check, which matches the exact operation and resource constraints against the grant. The broker accepts the same notice command arguments and returns the same JSON success and refusal shapes as the current CLI. Failed broker calls return a refusal without falling back to local dispatch. The broker is the job's only path to the owner's Orbit store. OS account permissions isolate owner state, credentials and operator sockets from the service account. Bound socket access, request size, time and concurrency.
4. To revoke or replace a deployment, the host first disables the grant, stops the unit and retires the old release. It enables a replacement only after approving its digest. Grant changes take effect at authorization of each new request. Reload and admission share a policy generation so a request authorized after revocation cannot use a stale grant. An already-authorized transaction may finish. Remove a UID binding before reassigning the account. Reserve a job name for the same logical job across deployments so another job cannot acquire its history or notices.

CLI selection of the local broker is routing only. The initial grant is local to this socket. `Agent` continues to carry managed session authority. `Runner` remains stamped by the managed dispatcher for its own run's operation. A verified host job receives only its configured operation grants. Ambient agent claims, operator override flags and TTY presence cannot add to those grants. A host job never poses as a crew and never holds `Operator`, `Agent` or `Runner` capability.

## 3. Notice ownership and records

Store the authenticated principal as `host_job` with its job name and canonical host ID. Record the notice author, the actor on each post, update and close event, and the actor in the governed audit record. This preserves authorship when an operator closes a job notice. For a verified request that is refused, record the job, operation, target when known and refusal code. For an unverified request, record the refusal with an unauthenticated actor. Crew, model, task and run fields are empty for a job. Existing records keep their original author and closer. CLI and dashboard notice readers can show the recorded job and host by name.

The broker derives the storage key in a reserved host-job namespace from the canonical host ID, job name and allowed logical key. The job supplies the logical key in CLI post and close. The derived key isolates dedupe across jobs and from existing notices. Ordinary post requests cannot write into this namespace. Job updates by key and closes by key or ID must match the original authenticated principal, home workspace and grant. Check ownership before returning notice data or reporting an inactive notice. A job cannot corroborate or mutate another caller's notice. Operators retain their existing moderation authority. Existing notice payload validation and persistence redaction apply on the broker path.

## 4. Per-job limits

Start with 40 state-changing posts per rolling hour, 20 state-changing closes per rolling hour, and one open notice per job across its grants. The relay runs every two minutes, so those budgets cover one update per failing pass and one close per alternating failure and recovery, with room for retries. Post and close have separate budgets, so frequent outage updates cannot prevent clearing the incident. Apply the existing workspace and owner global open limits as well. Use the fleet incident's 72-hour default as the upper bound for a job notice, so a revoked or stopped job leaves a bounded stale notice that an operator can close.

Count by canonical host ID and job name across processes, deployments and restarts. Check the rolling window and open limit in the owner store within the write transaction that persists the notice and event. Creation and effective updates consume the post budget, and an active-to-closed transition consumes the close budget. Exact repeats with no change and closes of already inactive owned notices consume neither. A rate-limited change returns the notice limit refusal with the next eligible time. Concurrent calls share the same budget.

## 5. First rollout and verification

On the scribe relay's owner host, migrate its systemd user unit to the dedicated account. Give the account access to the relay spool and a dedicated SSH credential restricted to the required scribe operations. Keep the spool reader contract and the existing `notice_error` path for refusals or unavailable Orbit calls. Grant one logical key, `scribe-relay-down`, in the constellation workspace. Prove that an outage opens or updates the fleet-visible incident with the relay's identity and that the next successful pull closes it as the same job. Retiring the grant returns the relay to its existing status and stale-spool reporting path.

Exercise requests from an unmapped UID, forged environment and body fields, a revoked grant and a changed deployment. Verify that post-only cannot close, out-of-scope workspace, kind, scope and key are refused, and one job cannot close another job's notice. Check recorded author and closer names, quota isolation across two jobs, concurrent writes at the limit, and persistence across a broker restart. Verify existing agent, runner and operator paths and old notice records. The rollout check needs the real service UID, spool permissions and restricted SSH key on the owner host.

## 6. Concerns & Honest Limitations

- The broker authenticates the service account. All code running as that UID can exercise its grant, including a compromised job or one that proxies requests. Deployment integrity and exclusive account use are prerequisites. Revocation bounds future calls and notice limits bound writes.
- If the broker or owner is unavailable, the relay cannot post or close a notice. It continues to record the failure in `status.json`. The initial transport is local to Linux and requires the workspace owner on the same host.
- Other owner-side jobs could use the same identity if they develop a notice-producing requirement. The umbrella canon fetch timer could report a stale mirror, and the task-publication timer could report a failed snapshot publication. Both jobs are currently paused. Their Git and SSH work remains outside these grants. Add an Orbit operation when a specific consumer needs it and its resource scope and limits can be defined.

## Task References

- ORB-33904 commissioned the design and named the relay as the first consumer.
- ORB-33887 filed the bug that the relay's notice post and close were denied as an unidentified caller.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
