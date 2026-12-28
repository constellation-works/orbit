---
type: context
summary: "Security policy: private reporting, supported releases, scope, sandbox limits and dashboard write binding"
last_validated: 2026-12-28
created_date: 2026-04-26
---

# Security Policy

## Reporting a vulnerability

[Report vulnerabilities privately on GitHub](https://github.com/constellation-works/orbit/security/advisories/new). Don't use public issues, pull requests, or discussions for security reports.

Include the affected version or commit, your environment, steps to reproduce, and what happened versus what you expected. A proof of concept or proposed fix is optional.

We aim to acknowledge reports within 7 days and triage them within 30 days on a best-effort basis. If we decline a report, we'll explain why. Once a patch is ready, we'll coordinate disclosure with you and credit you in the advisory unless you prefer otherwise.

## Supported versions

Fixes land on `main` and ship in the latest tagged release. Older tags do not receive backports.

## Scope

**In scope**

- The Orbit CLI, runtime, and crates published from this repository.
- Filesystem policy bypasses (`fsProfile`, `denyRead`, `denyModify`), sandbox or process-supervision escapes in `orbit-exec`, and audit-log tampering or omission.
- Authentication, authorization, or origin-check bypasses in `orbit web serve` and `orbit mcp serve`, and provider credential handling or redaction failures.

**Out of scope**

- Upstream dependency vulnerabilities. Report them upstream. Orbit updates dependencies once fixes are available.
- Attacks that require local code execution as the Orbit user or workspace write access, unless they cross a documented trust boundary.
- Social engineering of maintainers.
- Forks and third-party redistributions.

## Sandbox model and known limits

Store the [GitHub App](docs/config/32-github.md) RSA key in a regular owner-only file (mode `0600`). Orbit stores installation tokens under `state/github-app/` in its global data directory. Keep the directory owner-only (`0700`). Exclude both the key and cache from logs, attachments and shared backups. Anyone who can read the key can request installation tokens.

Orbit evaluates `fsProfile` and global `denyRead` and `denyModify` rules. Its agent sandboxes primarily confine writes. **Assume broad host reads and network access.** Orbit protects its secret stores and masks selected credential locations. The credential denylist is incomplete. Treat any workspace an attacker can modify during a run as untrusted.

- **macOS** uses `sandbox-exec`. Some provider state directories are writable by agents from other providers, and some providers can read login keychains. Glob protections have limits for new files and renamed paths.
- **Linux** uses Bubblewrap and refuses to start if it is unavailable, unless the executor explicitly permits fallback. Existing credential locations and user runtime directories are masked at launch. This leaves other IPC available, and masks cannot cover absent paths such as a `clock.env` created after launch.
- **Browser profiles** on the shared mask list include Safari, Arc, Edge and Chrome channels on macOS, and known Snap, Flatpak and XDG locations on Linux. A custom profile directory outside the list may remain readable. Use a covered profile for operator dashboards.
- **Both platforms** protect Git metadata from writes, check symlinks against their resolved paths, and pass agent environment variables through an allowlist. `proc.spawn` inherits the enclosing worker's sandbox.
- **Validation commands** run the implementer's code outside the agent sandbox, on the host with the rights of the Orbit user, by design. Operators choose and review those commands in workspace configuration (`workflow.required_validation_commands` and its post-sync and unlocked-path lists); see [workflow validation](docs/config/05-workflow-validation.md) for where each runs.

Report behavior that crosses these boundaries. For implementation details, see the [sandbox design](docs/design/policy-sandbox/2_design.md#7-sandbox--exec-primitives), the [Linux sandbox runbook](docs/runbooks/RB-11-linux-sandbox.md#why-the-probe-fails-closed), and the [agent environment reference](docs/config/10-execution.md#executionenv--the-agent-subprocess-environment).

## Dashboard writes

`orbit web serve` binds only to loopback. Its origin and trusted-host checks stop other sites and unlisted tailnet logins, but any local process reaches the port and can forge the Tailscale identity header. On every dashboard, with or without `--operator`, a `POST`, `PUT`, `PATCH` or `DELETE` is refused with `403 press_token_required` unless it carries the press token of a browser the operator enrolled, or arrives on the host's owner-only forward socket from another host's dashboard. When the server cannot read its press key it cannot check the token, so the write is refused with `503 press_verification_unavailable` instead, even for a token-bearing request; the refusal stays fail-closed and the browser keeps its enrolment. Tokens are keyed with a per-host key in `~/.orbit/run/press.key`, which agent sandboxes cannot read. A browser enrols with a one-use ticket URL that expires after five minutes, from `orbit web serve`, `orbit web connect`, `orbit web open`, the desktop app, or **Add a browser** in an enrolled dashboard. Tokens expire eight hours after enrolment. Open a new ticket URL to enrol again. `orbit web open --reset` replaces the key and signs every browser out. Reads need no token.

This guards against a sandboxed run writing through the dashboard as the person using it. It does not contain a process running unconfined as the operator's OS user, a run that writes provider homes directly, or script running inside the dashboard page. Report a write accepted without an enrolled browser or the forward socket. For details, see the [press binding spec](docs/design/operator-act/specs/press-binding.md#what-it-stops-and-what-it-leaves-open).
