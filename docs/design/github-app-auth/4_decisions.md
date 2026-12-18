---
title: GitHub App Auth — Decisions
owner: claude
created_date: 2026-12-07
updated_date: 2026-12-18
last_validated: 2026-12-07
status: Accepted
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

The operator approved these entries with the design on 2026-12-07.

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

## Classify GitHub refusals from `gh` diagnostic text

**Recorded:** 2026-12-09 · [ORB-34466]
**Paths:** `crates/orbit-tools/src/github_auth/refusal.rs` (`classify_github_refusal`)
**Principles:** CP-5 over CP-3: `gh` exposes no typed refusal cause, so the narrow mapping uses its observed wording while unknown wording remains an ordinary failure.

### Context

`gh` reports a refused call as plain text on stderr. For its high-level commands it does not
show GitHub's `X-Accepted-GitHub-Permissions` header or any other typed cause, so the wording of
the diagnostic is the only signal that tells a missing credential or permission apart from other
failures. The alternative was to drop that mapping and report every `gh` failure as ordinary;
`doctor` and the delivery lane could then no longer name the credential or permission that is
missing. The design kept the mapping ([2_design.md, Naming a missing permission](2_design.md#naming-a-missing-permission)).
STD-02@14 §R10 forbids classifying a failure from the text of a message, so this entry records the
deviation. It follows the scoped billing-text deviation in
[activity-job](../activity-job/4_decisions.md#preserve-usage-limit-resets-when-quota-diagnostics-overlap)
(ORB-24744).

### Decision

`classify_github_refusal` may map a `gh` diagnostic by substring to `GithubRefusal::Credential`
or `GithubRefusal::Permission`. This is a scoped deviation from STD-02@14 §R10 and covers that
function only. Under it:

- Callers branch on `GithubRefusal` and never on the text.
- Text the classifier does not recognise returns `None`. That is an ordinary failure, never a
  credential or permission refusal.
- `app`-mode permission reporting uses the granted-permission set, not the diagnostic text.
- No other module may match `gh` or GitHub message text under this decision. A new refusal
  class needs a structured cause from `gh` or its own decision.
- A change in upstream wording stops the substrings from matching, so the refusal falls back to
  `None`.

### Consequences

- A credential or permission refusal whose wording changes is reported as an ordinary failure
  until the substrings in `refusal.rs` are updated.
- Cost: the mapping is only as current as its substrings. A `gh` wording change silently turns a
  named credential or permission refusal into an unnamed failure.

## Owner exception: hermetic public-boundary App credential tests

**Recorded:** 2026-12 · [ORB-38150], decision `dr-a9cfc2a1378f7d10` ([ORB-37765])
**Principles:** CP-5 over CP-4: hermetic offline evidence that successful App-mode selection and credential isolation hold outweighs the maintenance cost of the four fixtures.

### Context

The repository admits a new test only for an observed, reproduced defect
([test and QA rules](../../agents/test-and-qa-rules.md#tests)). Successful GitHub App
mode selection and credential isolation had no reproduced functional defect, yet
tracked offline tests never exercised `GithubApp` selection through configuration,
installation-token isolation on registered requests, doctor App grant/reachability
probes, or network Git refusal with local Git continuing.
The rejected alternative was to keep the hold pending a reproduced defect
(decision option 2 in [ORB-38150]): preserve the finding and stopped evidence,
and reassess admission only when a functional defect is reproduced.

### Decision

The operator answered "Authorize a public-boundary exception" on 2026-12-17 in decision
`dr-a9cfc2a1378f7d10` ([ORB-38150]). [ORB-37765] may add hermetic public-boundary
coverage using synthetic installation credentials and isolated local fixtures (private
helpers may set up fixtures; assertions must exercise behavior reachable through the
registered tool, CLI or public API entry points) for exactly these four cases, and no
other new test:

- registered GitHub tool requests in App mode observing only the selected installation
  `GH_TOKEN` and `GH_HOST=github.com`, with personal, enterprise, config-dir and
  provider variables stripped
  (`github_auth_environment::registered_auth_status_uses_only_installation_credentials`
  in `crates/orbit-tools/tests/tools/github_auth_environment.rs`);
- CLI configuration selection (`[github] auth = "app"` and `[machine.github.app]`)
  driving a registered `orbit tool run github.auth.status` request with an isolated
  installation cache, plus workspace override back to `gh` mode
  (`github_capability_preflight::configured_app_mode_selects_installation_credentials_for_registered_request`
  in `crates/orbit-cli/tests/tool/github_capability_preflight.rs`);
- public `run_doctor_report` and `doctor_report_probes` coverage of App-mode
  installation grants, missing required grants, repository reachability/unreachability,
  and non-operator probe silence over a loopback App API and substitute `gh`
  (`doctor_runtime::github_app_doctor::github_app_doctor_reports_installation_grants_and_repo_reachability`,
  run inside `doctor_runtime::doctor_runtime_contracts` in
  `crates/orbit-cli/tests/workspace/doctor_runtime.rs`);
- public `run_git` coverage of pre-spawn network Git refusal in App mode, continued
  local Git operation, and default `gh`-mode reachability
  (`app_mode_refuses_network_git_before_spawn_but_allows_local_git` in
  `crates/orbit-common/tests/common/git_argv.rs`).

### Consequences

- CI verifies successful App-mode selection, credential isolation, doctor reporting and
  Git boundaries offline without live credentials or private-function assertions.
- No live credentials and no other speculative tests are admitted under this exception.
- Cost: these four fixtures require maintenance as the public authentication, doctor or
  Git boundary contracts change.

## Task References

- [ORB-33794] — design configurable GitHub auth: gh (default) or a GitHub App.
- [ORB-34466] — record the STD-02@14 §R10 deviation for `classify_github_refusal`.
- [ORB-24744] — preserve usage-limit resets when quota diagnostics overlap.
- [ORB-38150] — authorize the narrow owner exception (`dr-a9cfc2a1378f7d10`) for hermetic public-boundary App credential tests.
- [ORB-37765] — add the admitted offline public-boundary coverage for successful GitHub App mode and credential isolation.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
