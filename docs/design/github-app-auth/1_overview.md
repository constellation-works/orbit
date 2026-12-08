---
title: GitHub App Auth — Overview
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
stage: designing
next: "Daniel approves the draft before implementation begins (ORB-33794)"
feature: github-app-auth
doc_role: overview
type: design
summary: "A host chooses how Orbit authenticates to GitHub: the operator's gh credential (default) or a GitHub App installation whose short-lived token Orbit mints, shares across processes and routes to managed GitHub calls"
tags: [github-app-auth, security, github]
related_features: [crew-credentials, host-onboarding, task-publication, policy-sandbox]
related_artifacts: [ORB-33794]
---

# GitHub App Auth — Overview

Orbit authenticates to GitHub in one of two modes. `gh`, the default, is today's behaviour: the
operator's `gh` login or `GH_TOKEN`. `github_app` uses a GitHub App installation: Orbit signs a short
request with the App's private key, receives a token that lasts one hour and carries only the
installation permissions. Managed `gh`, Git and HTTP calls receive a lease. The mechanisms are in [2_design.md](./2_design.md), the decisions in
[4_decisions.md](./4_decisions.md) and the verified list of call sites in
[references/call-sites.md](./references/call-sites.md).

Daniel reviews this draft before implementation. The call-site inventory is pinned to `397e90c18d`.

## 1. Motivation

### The gap

| Observed | Cause |
|---|---|
| A landing waits on a decision because Orbit cannot read check runs on the owner host | The host's personal access token lacks the Checks read permission, and Orbit reports the refusal as an ordinary failed command |
| The host needs a renewable credential | Today the host depends on a manually provisioned personal credential |
| Every pull request, merge and comment Orbit makes is attributed to one person's account | The token is that account's |
| The token is edited by hand for each new private repository | A fine-grained token lists its repositories |
| A missing permission surfaces as a stalled task | No Orbit code maps GitHub's permission refusal to a class; `orbit doctor` has no GitHub check ([call sites](./references/call-sites.md#failure-classification-today)) |

Two things in Orbit's own code make any second mode hard today. `gh` is spawned through five
lanes that build its environment three different ways, and `git` through six runners, so there is
no one place to put a credential. And Orbit learns which account it is from `gh api user`, a call
an installation token cannot make.

### Intended outcome

- A host sets one key to choose the mode; a workspace may choose differently.
- In `github_app` mode no long-lived GitHub secret is in any process environment. The private key stays
  in one owner-only file; tokens last an hour.
- Managed GitHub calls take their credential from one provider.
- A missing permission is named, by `orbit doctor` before work starts and in the failure when a
  call is refused, in both modes.
- Orbit's commits, pull requests and authenticated mutations use the App's bot identity.

## 2. Core Concepts

- **Auth mode.** `gh` or `github_app`, from `github.auth`. Workspace overrides global; the built-in
  default is `gh`.
- **App credentials.** The App ID, the installation id and the path of the private key,
  under `machine.github.app`, global only. The config holds a path, never the key.
- **Installation token.** A token GitHub mints for one installation, valid for one hour, with the
  permissions granted to the App.
- **Credential provider.** The host component that prepares credentials for an authorized GitHub operation.
- **Token cache.** A host broker shares a lease from memory and coalesces concurrent refreshes.
- **Required permission set.** The list of App permissions Orbit's calls need. Doctor compares
  it with what the token was granted.
- **Acting identity.** The GitHub account Orbit acts as: the login in `gh` mode, the App's bot in
  `github_app` mode.

## 3. At a Glance

| Concern | File | Task |
|---------|------|------|
| Modes, config keys, scope and precedence | [2_design.md §1](./2_design.md#1-modes-and-configuration) | ORB-33794 |
| One credential provider for `gh` and `git` | [2_design.md §2](./2_design.md#2-one-credential-provider) | ORB-33794 |
| Minting, the token cache, refresh and clock skew | [2_design.md §3](./2_design.md#3-the-installation-token) | ORB-33794 |
| Failure modes and how a missing permission is reported | [2_design.md §4](./2_design.md#4-failures) | ORB-33794 |
| Attribution, review independence and merge authority | [2_design.md §5](./2_design.md#5-attribution) | ORB-33794 |
| Required App permissions | [2_design.md §6](./2_design.md#6-required-permissions) | ORB-33794 |
| Migration, doctor, docs and the operator's own steps | [2_design.md §7](./2_design.md#7-migration) | ORB-33794 |
| Delivery slices | [2_design.md §8](./2_design.md#8-implementation-slices) | ORB-33794 |
| Every call site and its route | [references/call-sites.md](./references/call-sites.md) | ORB-33794 |
| Standing rules | [4_decisions.md](./4_decisions.md) | ORB-33794 |

## Task References

- ORB-33794 — design configurable GitHub auth: gh (default) or a GitHub App.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
