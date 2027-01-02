---
type: context
summary: "Choose a GitHub CLI login or a GitHub App for Orbit’s GitHub requests, protect the host key and check installation access."
created_date: 2026-12-14
reader: "an operator configuring GitHub access on an Orbit host"
question: "which credential does Orbit use for GitHub requests?"
---

# GitHub authentication

Leave `github.auth` at `"gh"` for normal delivery. The default uses the host’s GitHub CLI login or token. A workspace setting overrides the global mode. Setting the App keys alone leaves the current mode unchanged.

**Delivery limitation.** App mode currently covers Orbit’s `gh` requests to `github.com`. Network Git operations such as fetching and pushing are blocked in this mode until they can use the installation. Keep delivery and task publication on `gh`.

## Select an installation

Only an operator can supply the three settings in the global `~/.orbit/config.toml`. Use the client ID from the App settings, the positive numeric installation ID and an absolute or `~/` path to an owner-only RSA PEM file. Store only the path in configuration. Use one installation per host.

```toml
[machine.github.app]
client_id = "Iv23liEXAMPLE"
installation_id = 12345678
private_key = "~/.orbit/secrets/github-app.pem"
```

To select that installation, set the following in the workspace or global configuration.

```toml
[github]
auth = "app"
```

Unknown modes, missing settings and workspace overrides of machine keys fail configuration loading. In App mode a credential error stops the request. To return to the host login, explicitly set `github.auth = "gh"`.

## Check access

Run `orbit doctor --check github-auth` (or `--all`) in a workspace with a GitHub origin. The `github-auth` row checks the key, requests a fresh installation token, compares the granted permissions with the ones Orbit needs and checks repository access. It reports the bot identity and server clock offset (bare `orbit doctor` omits `ok` rows). Check the client ID, key and clock on an authentication refusal. For a missing repository, check the installation ID and repository selection.

Orbit caches the installation token in the owner-only `state/github-app/` directory under its global data root. Processes share a refresh lock. Orbit normally refreshes when fewer than ten minutes remain. A temporary network failure can reuse an unexpired token. A rejected token cannot be reused.

Orbit supplies the installation token only to its own GitHub CLI children. Agent shells still follow [environment forwarding](01-environment.md). Review any personal tokens listed in `execution.env.pass` independently.
