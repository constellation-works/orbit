---
title: GitHub App Auth — Overview
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-08
last_validated: 2026-12-07
status: Accepted
stage: building
next: "Build slice 2, the GitHub App token: config keys, minting, the token store and refresh"
feature: github-app-auth
doc_role: overview
type: design
summary: "A host chooses how Orbit authenticates to GitHub: the operator's gh login (default) or a GitHub App installation whose short-lived token Orbit mints, shares across processes and hands to every gh and git call"
tags: [github-app-auth, security, github]
related_features: [crew-credentials, host-onboarding, task-publication, policy-sandbox]
related_artifacts: [ORB-33794]
---

# GitHub App Auth — Overview

The design offers two GitHub authentication modes. `gh`, the current default, uses the
operator's `gh` login or `GH_TOKEN`. The planned `app` mode uses a GitHub App installation: Orbit signs a short
request with the App's private key, receives a token that lasts one hour and carries only the
permissions the App was granted, and hands that token to every `gh` and `git` call it makes. The
mechanisms are in [2_design.md](./2_design.md), the decisions in
[4_decisions.md](./4_decisions.md) and the verified list of call sites in
[references/call-sites.md](./references/call-sites.md).

**Status.** The operator asked for this design and approved it on 2026-12-07 ([ORB-33794]).
Slice 1 was built by [ORB-33862]: the shared `gh` environment (`gh_environment`, which every `gh` child runs under), the typed `credential` and `permission` failures, and the `doctor` `github-auth` row. It did not build the single request builder. `gh_exec_request` and delivery's `build_vcs_request` remain two builders, and both compose their environment through `gh_environment`. Slice 1 status was checked at `6f993f13b7`; other code facts were read at `397e90c18d` (agent-main, 2026-12-07);
GitHub facts were read from docs.github.com on the same day.

## 1. Motivation

### The gap

| Observed | Cause |
|---|---|
| A landing waits on a decision because Orbit cannot read check runs on the owner host | The host's personal access token lacks the Checks read permission, and Orbit reports the refusal as an ordinary failed command |
| The token is a long-lived secret | A personal access token does not expire unless its owner sets a date, and it sits in the host's shell profile |
| Every pull request, merge and comment Orbit makes is attributed to one person's account | The token is that account's |
| The token is edited by hand for each new private repository | A fine-grained token lists its repositories |
| A missing permission surfaces as a stalled task | Before [ORB-33862], Orbit did not classify GitHub permission refusals or check GitHub auth in `orbit doctor` ([call sites](./references/call-sites.md#failure-classification-after-slice-1)) |

Before slice 1, Orbit's five `gh` lanes built their environments three ways. [ORB-33862]
centralized their environment; six `git` runners still need an App credential route. Orbit also
learns its account from `gh api user`, a call an installation token cannot make.

### Intended outcome

- A host sets one key to choose the mode; a workspace may choose differently.
- In `app` mode no long-lived GitHub secret is in any process environment. The private key stays
  in one owner-only file; tokens last an hour.
- Every `gh` and network `git` call Orbit makes takes its credential from one provider.
- A missing permission is named, by `orbit doctor` before work starts and in the failure when a
  call is refused, in both modes.
- Pull requests and merges show the App's bot account.

## 2. Core Concepts

- **Auth mode.** `gh` or `app`, from `github.auth`. Workspace overrides global; the built-in
  default is `gh`.
- **App credentials.** The App's client id, the installation id and the path of the private key,
  under `machine.github.app`, global only. The config holds a path, never the key.
- **Installation token.** A token GitHub mints for one installation, valid for one hour, with the
  permissions granted to the App.
- **Credential provider.** The one function that returns the environment a `gh` or `git` child
  needs for the workspace's mode.
- **Token store.** An owner-only file per installation that every Orbit process on the host
  reads, refreshed by one process at a time under a file lock.
- **Required permission set.** The list of App permissions Orbit's calls need. Doctor compares
  it with what the token was granted.
- **Acting identity.** The GitHub account Orbit acts as: the login in `gh` mode, the App's bot in
  `app` mode.

## 3. At a Glance

| Concern | File | Task |
|---------|------|------|
| Modes, config keys, scope and precedence | [2_design.md §1](./2_design.md#1-modes-and-configuration) | [ORB-33794] |
| One credential provider for `gh` and `git` | [2_design.md §2](./2_design.md#2-one-credential-provider) | [ORB-33862]: shared `gh` environment done; single request builder, `git` route and `app` mode planned |
| Minting, the token store, refresh and clock skew | [2_design.md §3](./2_design.md#3-the-installation-token) | [ORB-33794] |
| Failure modes and how a missing permission is reported | [2_design.md §4](./2_design.md#4-failures) | [ORB-33862] (slice 1 done) |
| Attribution, review independence and merge authority | [2_design.md §5](./2_design.md#5-attribution) | [ORB-33794] |
| Required App permissions | [2_design.md §6](./2_design.md#6-required-permissions) | [ORB-33794] |
| Migration, doctor, docs and the operator's own steps | [2_design.md §7](./2_design.md#7-migration) | [ORB-33794] |
| Delivery slices | [2_design.md §8](./2_design.md#8-slices) | [ORB-33862] (slice 1 done except the single request builder); later slices planned |
| Every call site and its route | [references/call-sites.md](./references/call-sites.md) | [ORB-33794] |
| Standing rules | [4_decisions.md](./4_decisions.md) | [ORB-33794] |

## Task References

- [ORB-33794] — design configurable GitHub auth: gh (default) or a GitHub App.
- [ORB-33862] — build the shared request environment, typed failures and doctor probes.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
