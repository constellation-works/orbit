---
title: GitHub App Auth — Design
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-18
last_validated: 2026-12-07
status: Accepted
feature: github-app-auth
doc_role: design
type: design
summary: "Mechanisms: the auth mode and its keys, one credential provider for gh and git, the installation token store and refresh, failure and permission reporting, attribution, the required permission set, migration and slices"
tags: [github-app-auth, security, github]
related_features: [crew-credentials, host-onboarding, task-publication, policy-sandbox]
related_artifacts: [ORB-33794, ORB-33862, ORB-37543]
---

# GitHub App Auth — Design

The operator approved this design on 2026-12-07. [ORB-37543] adds App authentication for `gh`. Network Git and acting identity remain planned. It specifies the two
auth modes, the one place
a GitHub credential enters a child process, how an installation token is minted and shared, what
fails and how it is reported, and what changes for the operator. File and line references are to
`397e90c18d`; the full call-site list is in [references/call-sites.md](./references/call-sites.md).

## 1. Modes and configuration

```toml
# ~/.orbit/config.toml (global)
[github]
auth = "app"                       # "gh" (default) or "app"

[machine.github.app]               # global only, like every machine.* key
client_id       = "Iv23liEXAMPLE"
installation_id = 12345678
private_key     = "~/.orbit/secrets/github-app.pem"
```

| Key | Scope | Meaning |
|---|---|---|
| `github.auth` | global, workspace may override | `gh`: the operator's `gh` login or `GH_TOKEN`, as today. `app`: an installation token |
| `machine.github.app.client_id` | global only | The App's client id, used as the token request's issuer. GitHub recommends the client id over the numeric app id |
| `machine.github.app.installation_id` | global only | The installation whose repositories this host works in |
| `machine.github.app.private_key` | global only | Absolute or `~/` path of the PEM key. Never the key itself |

**Precedence.** Workspace `github.auth`, then global `github.auth`, then `gh`. Keys inherit one
by one, as all Orbit config does.

**Why the split.** The mode is a workspace's to choose because a workspace's repository may lie
outside the installation (a personal repository, another organization); that workspace stays on
`gh` while the rest of the host uses the App. The credentials are the host's because a workspace
file must not be able to point Orbit at a secret on the host. `crews.<name>.env` set the same
rule for provider keys ([crew-credentials](../crew-credentials/2_design.md)).

**Load checks.** `machine.github.app` in a workspace file fails the load and names the key.
`github.auth = "app"` with any of the three App keys unset fails the load and names the missing
key. An unknown `auth` value fails the load. No error prints a key's content.

**One installation per host.** An installation belongs to one account. A second organization
needs a second installation id, and this design has one. Nothing observed needs two; when
something does, the key becomes a table keyed by repository owner.

## 2. One credential provider

### Before slice 1

`gh` runs through five lanes and `git` through six runners
([call sites](./references/call-sites.md)). Two `gh` lanes clear the environment to an allowlist
(`gh_environment`, `crates/orbit-engine/src/executor/automation/vcs/git/command.rs:284`). Three
inherit the whole parent environment, provider keys included
(`gh_exec_request`, `crates/orbit-tools/src/gh_request.rs:18`; `Command::new` in
`crates/orbit-core/src/app/automation/source/command.rs:282`). Engine `git` gets no GitHub
variable at all and relies on the operator's global credential helper or an SSH agent.

### The contract

Every `gh` child and every network `git` child Orbit starts for a workspace gets its GitHub
credential from one provider, and from nowhere else:

1. **One request builder for `gh`.** `gh_exec_request` builds every `gh` request with a cleared
   environment: the baseline, the `gh` allowlist that two lanes already use, and what the provider
   adds. The three inheriting lanes move to it. `orbit_exec::run_process` stays the spawn.
   *Status.* [ORB-33862] centralized the environment. [ORB-37543] uses `gh_exec_request` in delivery as well.
2. **`gh` mode.** The provider adds nothing. The allowlist passes the operator's `GH_TOKEN`,
   `GITHUB_TOKEN`, `GH_HOST` and `GH_CONFIG_DIR` through, as the engine lanes do today.
3. **`app` mode.** The provider sets `GH_TOKEN` to the installation token and `GH_HOST` to
   `github.com`, and removes `GITHUB_TOKEN`, both enterprise token names and `GH_CONFIG_DIR`, so
   `gh` cannot reach the operator's own login.
4. **`git` in `app` mode.** For a network subcommand (`push`, `fetch`, `ls-remote`, `clone`) the
   provider adds per-command git configuration through `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_n` and
   `GIT_CONFIG_VALUE_n`:
   - `credential.helper` set empty, which drops every configured helper, so the operator's stored
     credential is neither used nor overwritten;
   - `credential.https://github.com.helper` set to an inline helper that answers `get` with the
     username `x-access-token` and the token, read from a variable in that child's environment;
   - `url.https://github.com/.insteadOf` for `git@github.com:` and `ssh://git@github.com/`, because
     an installation token cannot authenticate SSH;
   - `GIT_TERMINAL_PROMPT=0`.

   The token is scoped by URL to `https://github.com`; a remote on any other host never sees it.
5. **`git` in `gh` mode** is unchanged.

**Never.** The token is never in argv, never in a remote URL, never written to `.git/config`,
and never in the environment of a process that is not the `gh` or `git` child that needs it
(STD-05 §R12).

**Who does not get it.**

| Child | In `app` mode |
|---|---|
| Agent provider processes (Claude, Codex and the rest) | Nothing new. They get `GH_TOKEN` only when the operator lists it in `execution.env.pass`, and then it is the operator's token, not the App's. Agents reach GitHub through the brokered `github.*` tools, which use the provider |
| Plugin builds | Nothing; they already deny the GitHub token names (`crates/orbit-tools/src/plugin/build/env.rs:26-34`) |
| Plugin source fetches | Nothing; a third-party repository is not the installation's to read |
| `orbit update`, the npm installer, repository scripts, CI workflows | Out of scope: unauthenticated, or run under CI's own token |
| The Copilot provider | Unchanged; it never forwards a GitHub token |

### The quota record

`github_quota` keys a host's quota record by a fingerprint of the token, which it reads with
`gh auth token` (`crates/orbit-tools/src/github_quota/request.rs:92-145`, `:178-185`). An
installation token changes every hour, so in `app` mode the record is keyed by installation id
and the `gh auth token` probe is skipped. An installation has its own rate limit: 5,000 requests
an hour, rising with repositories and users to at most 12,500.

## 3. The installation token

### Minting

1. Read the private key with `read_secret_file`
   (`crates/orbit-common/src/security/operator_env.rs:100`): it refuses a symlink, a file that is
   not regular, another owner, and any group or world permission bit.
2. Sign a request token (a JWT, RS256): issuer the client id, issued-at 60 seconds in the past,
   expiry 9 minutes ahead. GitHub allows at most 10 minutes and recommends the 60-second
   back-date for clock drift.
3. `POST /app/installations/{installation_id}/access_tokens` with that token as `Bearer`.
4. Keep from the response: `token`, `expires_at`, `permissions`, `repository_selection`, and the
   response's `Date` header.

The request is not narrowed by repository or permission: the installation's own grant is the
bound, and the operator sets it in GitHub.

Orbit does this itself with crates the workspace already has: `rsa` for the signature (it signs
release checks and DKIM today), `sha2`, `base64`, and `reqwest` for the one request
([decision](./4_decisions.md#orbit-mints-the-installation-token-itself)).

### The token store

One file per installation, `state/github-app/installation-<id>.json` under the data root, beside
`state/github-quota`:

```json
{
  "schema": "github.app_token/v1",
  "client_id": "Iv23liEXAMPLE",
  "installation_id": 12345678,
  "token": "…",
  "expires_at": "2026-12-08T04:00:00Z",
  "minted_at": "2026-12-08T03:00:00Z",
  "clock_offset_seconds": -2,
  "permissions": {"checks": "read", "contents": "write"},
  "repository_selection": "selected",
  "bot_login": "orbit-constellation[bot]"
}
```

- **Modes.** The directory is `0700` and the file `0600`, set at creation (STD-05 §R8). On load
  Orbit refuses a file that is a symlink, has another owner or is group- or world-accessible, and
  mints a new one (§R9).
- **Atomic.** The file is replaced by write-temp, `fsync`, rename (STD-03 §R5,
  `atomic_write_text`). A reader takes no lock and always sees a whole file.
- **Stale by config.** A file whose `client_id` or `installation_id` differs from the config is
  ignored.

### Refresh

A caller needs a token with at least **10 minutes** left.

1. Read the file. If the token has 10 minutes or more, use it.
2. Otherwise take the exclusive advisory lock for the cache record
   `state/github-app/installation-<id>.json`. Its sibling lock file is
   `.installation-<id>.json.lock` (`with_exclusive_file_lock_options` derives it from the cache
   path). Acquisition waits up to 30 seconds or the caller's remaining finite `gh` budget,
   whichever is shorter. A lock-cap diagnostic names the holder's PID, time and label only when
   advisory holder metadata is readable; the metadata can be absent, so the holder may be unnamed
   (STD-03 §R6, §R7).
3. Read the file again. Another process may have refreshed while this one waited.
4. If still short, mint (`GET /app` and `POST /app/installations/{id}/access_tokens`, each capped
   at 10 seconds or the caller's remaining finite `gh` budget, without starting the second request
   or the `gh` child once the budget expires), write, release. The same remaining budget also
   bounds any 401 refresh, retry and cache invalidation.

Many callers arriving together cause one mint. A new token does not revoke the old one, so a
child that was handed the old token minutes ago keeps working until that token's own expiry:
there is no window in which a held token is invalid. Ten minutes is longer than any `gh` or `git`
child Orbit starts is allowed to run before its deadline; a slice-2 check confirms that against
the deadlines in code.

### Clock skew

- **Minting.** The back-dated issued-at and the 9-minute expiry tolerate a local clock up to 60
  seconds fast or 9 minutes slow. Outside that GitHub refuses the request token, and Orbit's
  error says the clock is the likely cause.
- **Expiry.** `clock_offset_seconds` is GitHub's `Date` minus the local clock at mint. Remaining
  life is computed against the local clock plus that offset, so a wrong local clock does not
  stretch a token.
- **Backstop.** A `401` on a cached token invalidates it and triggers one mint and one retry.

## 4. Failures

`app` mode never falls back to the operator's `gh` login
([decision](./4_decisions.md#a-configured-auth-mode-never-falls-back-to-another)). Each failure
stops the call that needed the credential and names its cause.

| Failure | Detected | Result |
|---|---|---|
| Key file missing, unreadable, wrong owner, too open, or not an RSA key | at mint | Error names the path and the reason, never content. `doctor` reports it |
| Request token refused (`401` from `/app/...`) | at mint | Wrong key for this client id, or the clock is outside tolerance; the error says both |
| Installation not found (`404`) | at mint | Wrong id, or the App was uninstalled |
| Installation suspended, or another refusal | at mint | GitHub's message, redacted, with the installation id |
| Network failure at refresh, cached token still unexpired | at refresh | This includes an ordinary 10-second mint-request timeout while caller budget remains. Use the cached token and warn once per process, unless this is key verification or the cached token was rejected |
| Network failure at refresh, no usable unexpired cached token | at refresh | This includes an expired, missing or rejected cached token. It is a transient credential failure: runtime callers use their existing transient retry, then the task is held as for any GitHub outage |
| `401` on a call with a cached token | at the call | Invalidate, mint once, retry once. A `401` means GitHub did not perform the request, so the retry is safe for a write too |
| `403` "Resource not accessible by integration" | at the call | A permission failure, named as below |
| Repository outside the installation (`404` on a repository Orbit can name) | at the call | Error says the installation does not cover `owner/repo` and names the two fixes: add the repository to the installation, or set `github.auth = "gh"` for the workspace |
| Ordinary 30-second lock cap expires while caller budget remains or is unbounded | at refresh | Return the lock I/O timeout diagnostic. Holder details appear only when advisory metadata is readable; a missing record can leave the holder unnamed. Lock acquisition failure does not use the cached-token fallback |
| Finite caller deadline clips the lock wait or 10-second mint-request timeout and expires | at refresh | Return the caller's typed process timeout. A caller-clipped mint timeout does not fall back to a cached token, and no later mint request or `gh` child starts after the deadline expires |

A refresh that fails in the middle of a run fails the one call that needed it. The run's other
state is untouched; the next call tries again.

### Naming a missing permission

Before [ORB-33862], nothing mapped GitHub's permission refusal to a class
([call sites](./references/call-sites.md#failure-classification-after-slice-1)). Two changes, for both
modes:

1. **A typed class.** The private-VCS failure classes gain `credential` and `permission`.
   `403` with "Resource not accessible by integration" or "by personal access token" maps to
   `permission`; the missing-credential texts the delivery lane matched by hand map to `credential`.
2. **The permission is named.**
   - In `app` mode the token store holds the granted `permissions`. A permission failure reports
     the [required set](#6-required-permissions) minus the granted set, for example
     `the GitHub App installation lacks: checks=read`, and where to grant it.
   - In `gh` mode Orbit cannot read a token's permissions. `doctor` instead probes: one cheap
     read per required permission, each reported as granted, refused or unverified. A read shows read
   access only, so a required write permission stays unverified after a successful read.

`gh` does not show GitHub's `X-Accepted-GitHub-Permissions` header for its high-level commands,
so the report is built from the set difference, not from the header.

### Secrets in output

- The live token and the request token are registered with the process redactor by value when
  minted, so every durable writer masks them (STD-05 §R13, §R14).
- The shape rule needs a fix. It matches `gh[opsur]_[A-Za-z0-9]{36,}`
  (`crates/orbit-common/src/security/redaction/pattern.rs:363`). GitHub began issuing
  installation tokens in a longer format, `ghs_<app id>_<JWT>`, in April 2026; the underscores
  and dots in it stop that pattern after a few characters. The rule is widened before `app` mode
  ships.
- The key's path may appear in an error; the key never does. The token store file is never
  attached to a task, artifact or audit record.

## 5. Attribution

| | `gh` mode | `app` mode |
|---|---|---|
| Pull request author, merger, commenter | the token's account | the App's bot, `<slug>[bot]` |
| Commit author and committer | `orbit[<model>] <<role>@orbit.invalid>` by default ([workflow identities](../../config/12-delivery.md#identities)) | the same; git identity does not depend on who pushes |
| Commit signature | none | none; a commit pushed with git is unsigned unless signed locally |
| Who Orbit thinks it is | `gh api user` | the bot login, read from `GET /app` at mint and kept in the token store |

**Acting identity.** `gh api user` is refused for an installation token. `authenticated_login`
(`crates/orbit-runtime/src/host/forge/mod.rs:657`) takes the identity from the provider instead:
the login in `gh` mode, the bot in `app` mode. That identity is the default for
`pr.delivery_authors`, which decides which pull requests are Orbit's to close, settle or adopt
(`crates/orbit-core/src/app/task/pr_closure.rs:409`). GitHub spells a bot three ways across its
REST, GraphQL and `gh` JSON output; one function normalizes them, built against output captured
from the real bot.

**Review independence.** Orbit posts no forge approval: no code runs `gh pr review`. Its review
gate is its own, recorded on the task, and it reads GitHub's `reviewDecision` before landing.
`app` mode changes neither. The house rule that sessions sharing one account cannot review each
other on the forge is unaffected, because no session approves on the forge.

What does change: a pull request authored by the bot can be approved by the operator's own
account, since the author and the approver now differ. GitHub's rule is that an author cannot
approve their own pull request. Where a repository requires an approving review, that review
becomes possible for the operator and independent of Orbit.

**Merge authority.** Who may merge is decided inside Orbit (the resident `merge` right and the
operator), and audited there. On GitHub the merge is the bot's in `app` mode. A ruleset that
names who may push or merge must admit the App.

**Truth of the record.** The forge stops attributing an agent's actions to a person. Orbit's own
audit still names the agent, model and right behind each action.

## 6. Required permissions

Repository permissions for the App, from the calls in
[references/call-sites.md](./references/call-sites.md):

| Permission | Level | Needed for |
|---|---|---|
| Metadata | read | Every call; GitHub requires it |
| Contents | write | `git push` of task branches and `refs/orbit/*` evidence refs, deleting a merged head, reading a file at a ref, task publication |
| Pull requests | write | Create, edit, ready, close, reopen, label, request reviewers, update the branch, merge |
| Checks | read | Check runs, check suites, annotations and the status rollup that gate landing |
| Commit statuses | read | `commits/{sha}/status` and status contexts in the rollup |
| Actions | write | Read runs, jobs and logs; re-run failed jobs |
| Workflows | write | Pushing a branch that changes a file under `.github/workflows/`. Without it GitHub refuses that push |
| Issues | write | Creating a label with `gh label create` (to be confirmed by the slice-1 probe) |
| Dependabot alerts, Code scanning alerts, Secret scanning alerts | read | The security sweep only; a host that does not run it leaves them out |

`Workflows: write` is the widest grant. A host that leaves it out keeps working; a task that
edits a workflow file then fails at push with the permission named.

The required set lives in one table in code beside the provider. Each row names the permission,
the level, the feature that needs it and whether it is optional. `doctor` and the failure report
both read it.

## 7. Migration

### Switching

- **To `app`.** Set the three `machine.github.app` keys and `github.auth = "app"`. The next
  command reads the config; no restart of a drain is needed for new children, and a child already
  running keeps the credential it started with.
- **Back to `gh`.** Set `github.auth = "gh"`. The token store file is left to expire; nothing
  reads it.
- **Pull requests opened before the switch** were authored by the old account. For as long as
  any are open, `pr.delivery_authors` lists both identities; otherwise Orbit stops treating its
  own older pull requests as its own. `doctor` says so when it finds open Orbit pull requests by
  an author not in the list.

### Doctor

A new `github-auth` row, in both modes:

- the mode and where it was set (workspace or global);
- the acting identity;
- one probe per required permission, each granted, refused or unverified, with the feature that
  needs it; the row is healthy only when every required permission is verified at its level;
- whether the workspace's remote is on `github.com` and reachable with the credential.

In `app` mode also: the key file passes the secret-file checks and parses; GitHub accepts the
request token; the installation exists and covers the workspace's repository; the clock offset;
the granted set against the required set. `doctor` runs only when the operator runs it, so its
requests are ones the operator started (STD-05 §R20).

### Docs that change

`docs/config/02-machine.md` (the App keys), a new page for `[github]`, `docs/config/01-environment.md`
(what `GH_TOKEN` means in each mode), `SECURITY.md` (the key file and the token store),
`docs/runbooks/RB-08-executor-onboarding.md`, `docs/runbooks/RB-19-task-publication.md`, the
`orbit-setup` skill references that describe `gh` sign-in, and the website's config reference.

### Breaking changes

None to a public contract. Two behaviour changes ship with slice 1, in both modes:

- Three `gh` lanes stop inheriting the whole parent environment. A host that relied on a variable
  outside the allowlist reaching `gh` there (a proxy variable, a CA bundle path) must add it to
  the allowlist. The two engine lanes already run this way, so the allowlist is proven for the
  calls they make, not for every host.
- A GitHub permission refusal becomes a typed `permission` failure where it was an untyped one.

### The operator's own steps

Creating the App, its key and its installation involves credentials, so these are the operator's
and no agent performs them:

1. In the organization's settings, register a new GitHub App. Turn the webhook off; Orbit
   receives none. Restrict installation to this account.
2. Grant the repository permissions in [§6](#6-required-permissions). Grant no organization or
   account permission.
3. Generate a private key. GitHub downloads a PEM file.
4. On each host that will use `app` mode, place the file at `~/.orbit/secrets/github-app.pem`
   and set its mode to `0600`. Do not paste it into a chat, a task or a config value.
5. Install the App on the organization, on all repositories or on the chosen ones.
6. Note the client id (the App's settings page) and the installation id (the number at the end
   of the installation's settings URL).
7. Set the three `machine.github.app` keys, then `github.auth = "app"`.
8. Run `orbit doctor` and grant whatever it reports missing; GitHub asks the installation's owner
   to accept an added permission.
9. Where a ruleset names who may push or merge, add the App.
10. Set `pr.delivery_authors` to both identities until the older pull requests are closed.
11. After a period he chooses, revoke the personal access token.

## 8. Slices

Each lands and is seen working before the next is filed.

1. **Shared `gh` environment, typed failures, `doctor` probes.** Done in [ORB-33862]; no new mode.
   Shipped: both `gh` request builders compose their environment through `gh_environment` (the
   cleared baseline, the `gh` allowlist and the active provider's variables), so provider variables
   reach both; the `credential` and `permission` classes; and the `github-auth` row with
   per-permission probes. This alone names today's missing Checks permission.
   Not shipped: the single request builder of §2 item 1. `gh_exec_request` and delivery's
   `build_vcs_request` are still two builders.
2. **The token.** [ORB-37543] also completes the single `gh` builder and keys quota records by installation to avoid probing personal credentials. Config keys, minting, the token store, refresh, the redaction fix, the `app`
   provider for `gh` children, `doctor`'s App checks.
3. **`git`.** The per-command credential and URL configuration for every network runner, and
   task publication.
4. **Identity and quota.** The acting identity from the provider, bot login normalization,
   `pr.delivery_authors` guidance, the quota record keyed by installation.
5. **Docs** in the code change of each slice; the runbooks and the skill references with slice 4.

## 9. Concerns & Honest Limitations

- **A live token is on disk for an hour.** It is owner-only, like the key beside it, and the key
  is the stronger secret. A process running as the operator can read both; neither mode defends
  against that.
- **The key file is the whole trust.** GitHub's advice is a key vault that signs without
  releasing the key. This design reads a file. A vault is a later change to one function.
- **No agent shell gets the App's token.** An agent that runs `gh` itself uses the operator's
  token if `execution.env.pass` lists one, so a host that wants no personal token anywhere removes
  it from `pass` and relies on the `github.*` tools.
- **One installation per host.**
- **Not verified.**
  - Whether a fine-grained personal access token can be granted Checks read at all; GitHub's
    pages read for this design do not say.
  - The bot's commit email form and the three spellings of its login.
  - Whether GitHub starts workflows for pushes and pull requests made with an installation token
    the way it does for a personal token. Orbit's landing gate depends on those runs.
  - Which permission `gh label create` and the GraphQL branch-protection read need.
  - That every `gh` and `git` child's deadline is under 10 minutes.
  - How the owner host's `git` authenticates today, and whether its remotes are HTTPS or SSH.
  - The line numbers of nine engine `git` sites were confirmed by search, not by reading each
    call ([call sites](./references/call-sites.md#not-determined)).
- **Offline fixture coverage vs. live verification.** Hermetic public-boundary fixtures ([decision](./4_decisions.md#owner-exception-hermetic-public-boundary-app-credential-tests)) cover configuration-selected App mode and registered GitHub requests with isolated installation credentials (`GH_TOKEN` and `GH_HOST=github.com` only), doctor installation grants and repository reachability over a loopback App API and substitute `gh`, network Git refusal before spawn with local Git still running, and default `gh` mode. Live App registration, real GitHub API responses and installation checks still require the operator.

## Task References

- [ORB-37765] — add offline public-boundary coverage for successful GitHub App mode and credential isolation.
- [ORB-37543] — add the installation token provider, settings and App checks for `gh`.

- [ORB-33794] — design configurable GitHub auth: gh (default) or a GitHub App.
- [ORB-33862] — build slice 1, including typed failures and doctor probes.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
