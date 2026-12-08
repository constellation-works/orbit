---
title: GitHub App Auth — Decisions
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
feature: github-app-auth
doc_role: decisions
type: design
summary: "Decisions: a configured auth mode never falls back to another; Orbit mints the installation token itself; the token is shared through an owner-only file"
tags: [github-app-auth, security, github]
related_features: [crew-credentials]
related_artifacts: [ORB-33794]
---

# GitHub App Auth — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

These entries are proposed with the design and take effect when the operator approves it.

## A configured auth mode never falls back to another

**Recorded:** 2026-12 · [ORB-33794]

### Context

When the App's token cannot be minted (a missing key, a suspended installation, GitHub
unreachable), the operator's own `gh` login is usually still present on the host and would work.
Falling back to it would keep a drain moving. It would also make a pull request appear under a
person's account when the host is configured to act as the App, and widen what Orbit can touch
from the installation's repositories to everything that person can reach, with nothing on the
forge to show which credential acted.

### Decision

A host or workspace that selects an auth mode gets that mode or a named failure. Orbit never
tries a second credential when the configured one fails. This holds for any mode added later.
The switch between modes is a config change the operator makes, and it is visible in the config.

### Consequences

- An action on the forge is always attributable to the configured identity.
- `app` mode removes the operator's token names from the child environment so `gh` cannot make
  the fallback on its own.
- Cost: an outage of the App path stops GitHub work on that host until the operator fixes it or
  switches the mode by hand, even while a working personal login sits beside it.

## Orbit mints the installation token itself

**Recorded:** 2026-12 · [ORB-33794]
**Paths:** `crates/orbit-tools/src/github_auth/` (planned)

### Context

Minting needs an RS256 signature over a small JSON document and one authenticated `POST`. Three
routes were open. `gh` cannot be used for the request without putting the signed request token in
argv, which STD-05 §R12 forbids. A third-party helper (a `gh` extension or a small script) would
handle the private key in code Orbit does not review. The workspace already depends on `rsa`,
`sha2`, `base64` and `reqwest`.

### Decision

Orbit signs the request token with the `rsa` crate and sends the one request with `reqwest`. No
JWT crate and no external helper is added. This is the only code in Orbit's crates that calls
GitHub's API directly with a credential; every other call stays behind `gh`.

### Consequences

- The private key is read by Orbit's own secret-file reader and by nothing else.
- A reader who knows that Orbit reaches GitHub only through `gh` will find one module that does
  not, and this entry is why.
- Cost: Orbit owns a small piece of token-signing code and gains an HTTP client dependency in a
  crate that did not have one; `ARCHITECTURE.md` and the dependency record change with it.

## The installation token is shared through an owner-only file

**Recorded:** 2026-12 · [ORB-33794]
**Paths:** `state/github-app/installation-<id>.json` (planned)

### Context

Orbit is many short processes: each CLI call, each worker, each tool broker. A token held only in
memory would be minted once per process, hundreds of times a day, and every mint is a network
call that can fail in front of a `gh` command that would otherwise have worked. The alternative
that keeps the token off disk and still shares it is a long-lived broker process, which the host
does not otherwise need.

### Decision

The current token is kept in one owner-only file per installation, replaced atomically and
refreshed under a file lock. Processes read it without a lock.

### Consequences

- One mint an hour per installation, whatever the number of processes.
- A secret that Orbit minted sits in Orbit's state directory for up to an hour. The private key,
  a stronger secret, is on the same disk under the same owner.
- Cost: a process running as the operator can read a live token from a known path; and the token
  store is a second place, after the key file, that a host backup must exclude.

## Task References

- [ORB-33794] — design configurable GitHub auth: gh (default) or a GitHub App.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
