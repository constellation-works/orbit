---
title: GitHub App Auth — Design
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
feature: github-app-auth
doc_role: design
type: design
summary: "Mechanisms: the auth mode and its keys, one credential provider for gh and git, the in-memory installation token cache and refresh, failure and permission reporting, attribution, the required permission set, migration and slices"
tags: [github-app-auth, security, github]
related_features: [crew-credentials, host-onboarding, task-publication, policy-sandbox]
related_artifacts: [ORB-33794]
---

# GitHub App Auth — Design

Orbit will select a credential for each managed GitHub operation. This design awaits Daniel's
approval. The [call-site inventory](./references/call-sites.md) describes the existing paths at
`397e90c18d`.

## 1. Modes and configuration

```toml
# ~/.orbit/config.toml
[github]
auth = "github_app" # "gh" (default) or "github_app"

[machine.github.app]
app_id = 123456
installation_id = 12345678
private_key = "~/.orbit/secrets/github-app.pem"
```

| Key | Scope | Contract |
|---|---|---|
| `github.auth` | Global and workspace | Workspace value wins, then global, then `gh`. An operator can copy just this table into a workspace configuration. |
| `machine.github.app.app_id` | Global only | Positive GitHub App ID. Use as the JWT issuer and verify it against `GET /app`. |
| `machine.github.app.installation_id` | Global only | Positive installation ID. The host configures one installation. |
| `machine.github.app.private_key` | Global only | Absolute path or `~/` path resolved against the operator's home. The operator provisions the key file outside every checkout. |

Orbit loads the effective mode from trusted operator configuration for the registered workspace.
Managed workers use the host's settings for that workspace, independent of candidate files. A
workspace can select a mode for its own operations. It cannot change the installation, key path,
allowed GitHub host, or the repository bound to a brokered task. Config validation names an
unknown mode, misplaced machine key, or missing App field. In `gh` mode the machine may omit
all App fields. Orbit reports failures under the selected mode and never changes credentials
implicitly.

## 2. One credential provider

The trusted host resolves the effective mode, target, and operation for all five `gh` lanes and
managed network Git runners in the [inventory](./references/call-sites.md). It passes a credential
context into the existing requesting layers. A low-level Git helper receives per-call settings
from its caller and does not read higher-layer config. The host supplies typed operations to
brokered tools. Free-form shell commands and plugin code have no credential acquisition route.

| Transport | `gh` | `github_app` |
|---|---|---|
| `gh` child | Use today's token precedence (`GH_TOKEN`, then `GITHUB_TOKEN`) or the host's saved sign-in. Preserve existing supported host, config, proxy and CA settings. | Clear the environment and assemble an allowlist. Set `GH_TOKEN` immediately before spawn for an admitted GitHub.com command with a validated repository argument. Use an isolated `GH_CONFIG_DIR`, disable prompts, and omit alternative tokens, tracing, pager/editor hooks, and extension or alias execution. Replace self-identity and auth-status calls with provider queries. |
| Network Git child | Use the runner's existing Git helper, askpass or SSH behavior. | Resolve fetch and push destinations independently. Accept GitHub.com HTTPS and canonical GitHub SSH forms converted to HTTPS for this command only. Supply a trusted credential helper by transient command configuration. It answers only `get` for HTTPS, exact host and admitted repo path using `x-access-token` and the leased token. Clear inherited helpers and askpass, disable prompting, tracing, hooks and recursive submodule access, and disallow redirects and arbitrary remote helpers. Keep the repo's configured remote and credentials untouched. |
| Direct HTTP | Keep public downloads anonymous. | The App client sends the JWT only to `GET /app` and the installation token endpoint at `api.github.com`. Workspace GitHub REST clients receive the installation token in a per-request `Authorization` header, scoped to the approved API origin and operation. Public user lookup and workspace-independent updater/installer downloads keep their existing routes. Follow download redirects without forwarding an authorization header. |

Use an explicit HTTPS URL after checking the effective remote and configured rewrites. The managed
Git command must isolate credential and network control settings from candidate Git config.
Local-only Git commands and third-party plugin fetches get no installation credential. For
`gh` subcommands that cannot safely run with an installation token, use a documented GitHub App
REST or GraphQL operation behind the same provider. Verify each replacement against its existing
output contract.

Acquire leases after queue and rate-limit admission, immediately before dispatch. The
`github_quota` record uses GitHub host, App ID and installation ID in App mode. Refreshing the
token preserves that rate-limit identity. The quota probe asks the provider for the account
without running `gh auth token`. The installation rate-limit request uses the same token
injection path as other GitHub API reads.

## 3. The installation token

### Minting

The host broker opens the operator-provisioned key with owner, mode and regular-file checks
under STD-05. Reuse the existing secret-file checks and add no-follow open and descriptor-based
validation where needed. Parse the PEM in memory and sign with RS256 using the workspace's
`rsa`, `sha2` and `base64` dependencies. Use numeric App ID as `iss`, set `iat` 60 seconds
behind local UTC and `exp` 8 minutes ahead, within GitHub's ten-minute limit. The broker sends
the JWT as a bearer credential over verified TLS. It mints with
`POST /app/installations/{installation_id}/access_tokens` and reads the returned expiry and
granted permissions. Installation scope comes from Daniel's selected repositories and grants.
The broker checks coverage with `GET /installation/repositories` using the installation token
and issues leases only for covered, host-registered repositories.

Use the response's authenticated server `Date`, adjusted conservatively for the request
round-trip and timestamp precision, to derive a local monotonic expiry. Bound the lifetime by
the documented one hour and reserve at least a minute before expiry for transport and skew.
Fail closed if the clock or response cannot support a reliable bound. Invalidate the cache on
resume from suspend or detection of a wall/monotonic discrepancy. `doctor` reports offset and
whether the signing clock is usable.

See [GitHub's JWT contract](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app)
and [installation token response](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app).

### Sharing and refresh

Run a host-side broker under the operator's service account, supervised by the OS service
manager. It holds one in-memory entry per GitHub host, App and installation. Orbit processes
share it over a local Unix-domain socket. Use a `0700` owner-only directory, a `0600` socket,
OS peer credentials, close-on-exec descriptors, bounded messages, and deadlines. An exclusive
startup lock protects socket creation and stale socket replacement. The lock and socket
contain no key or token bytes. A restart starts with an empty cache.

The socket is reachable only from trusted Orbit host processes. Place it and the key in
directories the host can mask or deny as whole trees before any agent launches, including if
a socket or key is created later. Verify Linux and macOS isolation before enabling the mode.
Hide the broker and credential-bearing processes from agent process inspection and core dumps.
Use the existing authorized tool broker to run GitHub operations on the host. It returns
sanitized results and never exposes a lease to the agent. If isolation cannot be enforced on
a host, App mode fails admission there.

Refresh when fewer than ten minutes remain or a requested operation would outlast the usable
lease. The broker starts one mint per installation and coalesces concurrent requests. It drops
its state lock before network I/O, publishes a complete replacement on success, and wakes
bounded waiters. Installation tokens are immutable leases. Normal rotation leaves leases
already handed to children valid until their deadlines. On a transient refresh failure, a
caller may use the previous lease only if its remaining usable lifetime covers the whole
operation. Otherwise it receives a retryable credential error. Bound each child and HTTP
attempt by the remaining lease, including setup and termination. An expired lease is never
handed out and a child cannot run beyond its lease deadline. Retry backoff and waits occur
before the next lease acquisition.

A definitive authentication rejection invalidates only the lease generation that failed,
preserving any refresh that already won the race. Retry a read once with a new lease. Retry a
write only when the provider confirms rejection before application, or when the existing
operation's pinned head and reconciliation prove replay safe. An ambiguous mutation is
reconciled against the remote before another write.

## 4. Failures

| Failure | Behavior |
|---|---|
| Key missing, unreadable, malformed, or access checks fail | Name the config field and reason. `doctor` checks the key independently even with a valid cache. |
| JWT rejected | Report App identity, key configuration or clock mismatch as possible causes. Return only a sanitized status and request ID. |
| Installation revoked, suspended or missing | Clear the affected cache entry and refuse new leases. A currently running request can receive a GitHub refusal immediately. |
| Broker unavailable or refresh deadline reached | Report the unavailable service or timed-out operation. No mint outside the broker. |
| Transient refresh failure | Use an eligible existing lease as described above or return a typed retryable error. Never pass an expired credential. |
| Rate limit or ruleset denial | Preserve the rate-limit/reset or branch-policy reason. |
| Permission refused or repository unavailable | Identify the operation, repository, and required permission when evidence supports it. A 404 can be a hidden private resource, a missing object or an installation scope issue. Check installation scope before calling it a permission error. |

Attach operation-specific permission requirements to the managed call. For App mode compare
the token's grants with the operation's required level, use trusted GitHub permission headers
where available, and report only the confirmed missing grant. For example,
`Cannot read check runs for constellation-works/limbus. Grant the GitHub App Checks: Read and approve the updated installation permissions.`
In `gh` mode use endpoint-specific read probes and the documented requirements. If a response
doesn't establish a missing grant, report that the operation was denied and name the grant to
verify. HTTP status alone cannot distinguish a permission failure from a rate limit or policy
denial.

The PEM, JWT and installation token never enter argv, config values, files created by Orbit,
task records, captured results or logs. The provisioned PEM is read from its operator-owned
file. Register ephemeral secret values with the existing redactor before any child or HTTP
response can be observed. Cover legacy and newer installation-token formats as well as
authorization headers and escaped forms. Failures use sanitized structured fields and never
dump raw mint responses, helper output, request objects or child environments. Test redaction
before enabling App mode.

## 5. Attribution

For App identity, obtain the slug from authenticated `GET /app`. Look up the public
`<slug>[bot]` user and verify its GitHub user ID. Use the verified noreply address
`<bot-user-id>+<slug>[bot]@users.noreply.github.com`, where the ID is the bot user's ID.
`gh api user` is the existing `gh`-mode lookup and cannot authenticate as an installation.
`doctor` checks the identity and an operator-approved staging run verifies GitHub's commit
association. Never substitute a human account when the expected bot identity cannot be resolved.

| Surface | `github_app` behavior |
|---|---|
| PR author and authenticated mutations | GitHub records `<slug>[bot]`; Orbit's audit keeps the initiating principal, task and authority. |
| Orbit-generated commits | Set both Git author and committer name/email to the bot for implementation, review repair, publication and evidence commits. During rebase or cherry-pick, preserve the original author of an imported commit and use the bot as committer. Leave existing history intact. `gh` mode retains its current identities. |
| Forge-generated merge commits | GitHub controls the final author, committer and verification metadata. Verify the chosen merge method's attribution in the staging run; the App always acts as the merge request's authenticated principal. |
| DCO and signature requirements | The App token does not sign a Git commit. Preserve existing trailers on imported commits. Do not add a human sign-off or repurpose the App private key for signing. Before enabling the mode, Daniel must confirm that bot commits meet the repository's policy or arrange an approved bot signing or sign-off mechanism. Required signing or DCO remains a landing gate. |

Normalize bot identity using the canonical login and verified user ID where available so forge
closure, adoption, superseded-PR handling and external merge settlement use the same comparison.
Explicit `pr.delivery_authors` remains an override. Retain the previous delivery identity during
migration while its PRs are open.

GitHub rejects self-approval, and under the house rule sessions sharing one App bot supply no
independent forge approval. Orbit does not submit forge approvals. Its internal review gate and
exact-revision checks still apply, and agent roles remain distinct from the forge credential.
Daniel can approve a bot-authored PR from his own account when GitHub counts his review under
the repository's rules. He can also merge it with his normal repository rights if all gates
allow it. For an Orbit-initiated merge, Orbit still checks operator or resident merge authority and
the reviewed head. GitHub still checks protections, required checks, and its own permission
rules for the App. Do not assign App bypass rights to satisfy a failing review or check.

See [App bot identity](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/differences-between-github-apps-and-oauth-apps#token-based-identification)
and [GitHub review rules](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/reviewing-changes-in-pull-requests/approving-a-pull-request-with-required-reviews).

## 6. Required permissions

Install on **only selected repositories**. This is the minimum repository set for the normal
Orbit delivery lane, with additional grants tied to the capability that needs them.

| Repository permission | Level | Operation |
|---|---|---|
| Metadata | Read (automatic) | Resolve repositories, branches, active branch rules, and the installation's repository access. This includes detailed repository ruleset reads. |
| Contents | Write | Git push and ref cleanup, repository file reads, task publication where enabled, and REST PR merge. |
| Pull requests | Write | PR creation, editing, labels, reviewer requests, draft state, closure, and branch refresh. The REST create-label endpoint accepts this grant, so no separate Issues grant is required. |
| Checks | Read | Read check runs, check suites, annotations and required checks. |
| Commit statuses | Read | Read commit statuses and status contexts used by landing. |
| Actions | Read | Read workflow runs, jobs and logs. Upgrade to Write only when Orbit reruns failed jobs. |
| Workflows | Write, only when required | Push commits that change workflow files. A host without it can still deliver other changes. |
| Dependabot alerts, Code scanning alerts, Secret scanning alerts | Read, independently optional | The corresponding enabled security sweep. |

Use the [REST permission catalog](https://docs.github.com/en/rest/authentication/permissions-required-for-github-apps),
[merge endpoint](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request),
[label endpoint](https://docs.github.com/en/rest/issues/labels#create-a-label), and
[branch rules endpoint](https://docs.github.com/en/rest/repos/rules#get-rules-for-a-branch).
No organization or account grant is needed for the listed delivery operations. The implementation pilot must verify the GraphQL protection fields with the baseline grants. If a policy field is unavailable, keep landing held as unreadable. Prefer equivalent
metadata-readable endpoints and seek approval for any broader grant an existing operation actually
requires.

## 7. Migration

### Operator steps

After approval and implementation, Daniel registers an organization-owned GitHub App in
`constellation-works`, disables the webhook, and restricts installation to that organization.
He grants the minimum repository permissions above, enables Actions Write if failed job reruns
are part of the pilot, and adds other optional grants only for enabled operations. He generates
and downloads a private key and provisions it on the pilot host outside all checkouts, owned
by the service account with mode `0600` in a `0700` directory. He records the App ID from the
App settings and the installation ID from the installation settings. He installs on selected
repositories, including the pilot repository, using the organization's administrative account.
Any later permission increase requires the installation owner's acceptance.

Daniel starts the broker as the operator service account and reloads or restarts long-lived
Orbit processes at a run boundary. He sets the three machine fields globally and
`github.auth = "github_app"` in the pilot workspace first. He runs `orbit doctor`, stages a
PR to verify bot identity, workflow emission, required check reads and protections, then widens
the host's default if desired. Workspace overrides continue to win. Keep both identities in
`pr.delivery_authors` until old PRs are settled. To roll back, set the workspace or global mode
to `gh`, clear conflicting workspace overrides, and reload or restart at a run boundary.
Verify the existing login or PAT and remote access. Stop the broker when no workspace uses it.
The operator can revoke the App key or remove the installation in GitHub if decommissioning it.

### Doctor and documentation

Report the source of the effective mode, the authorized actor, repository and transport,
installation coverage, key file and broker health, clock offset and remaining lease time, and
per-capability grants. Check the required paths with non-mutating probes. Distinguish granted
reads, grants reported by GitHub, and write operations that a read probe cannot prove.
In `gh` mode diagnose credential absence and Checks access without printing the token. Run
update and rollback checks as the same service account that will perform delivery.

Update `docs/config/01-environment.md`, `docs/config/02-machine.md`, the GitHub config reference,
`docs/config/10-execution.md`, `SECURITY.md`, and the executor-onboarding and task-publication
runbooks. Update the shipped skills listed in the inventory alongside their code changes. Add
the provider, broker trust boundary and any new cross-crate dependency to `ARCHITECTURE.md`.
The default retains existing GitHub auth, Git credential handling and commit identity.
App mode is opt-in. Test legacy proxy and CA propagation before sharing the new builder with
`gh` mode. If implementation must remove supported environment pass-through or change an
existing public contract, record it as a separate breaking change before delivery.

## 8. Implementation slices

1. Map each managed operation to its required grants and route through the credential provider.
   Keep `gh` as the default. Add typed failures and the read-only doctor probes.
2. Add the broker, App config, lease and clock handling, exact-value redaction, and stable quota
   identity. Verify refresh, crash/restart, deadline, and sandbox isolation under deterministic
   tests without live secrets.
3. Cover Git HTTPS, direct HTTP, actor resolution and bot commit identity. Exercise the actual
   `gh`, Git and API paths with fixture credentials and a fake transport. Enable App mode only
   when every managed lane uses the provider.
4. Daniel provisions the installation and runs the opt-in staging verification. Confirm that
   App-authenticated pushes and PR events emit checks, that the minimum grant set works for
   the selected features, and that human approvals satisfy the repository's rules.
   [GitHub workflow triggering](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow#triggering-a-workflow-from-a-workflow).

## 9. Concerns & Honest Limitations

- A same-user process outside Orbit's sandbox belongs to the operator trust domain. App mode
  relies on instrumented isolation for untrusted workers and on protecting the operator's
  service account and key.
- The first implementation covers GitHub.com and one installation per host. Repository policy,
  CI triggers, and signing requirements still vary and are verified in the operator's pilot.
- Source inspection establishes today's routes. App authentication and bot attribution need the
  operator-provisioned installation before they can be verified against GitHub.

## Task References

- ORB-33794 — design configurable GitHub auth.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
