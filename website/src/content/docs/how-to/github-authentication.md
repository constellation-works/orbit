---
title: Authenticate with a GitHub App
description: "Run Orbit's GitHub calls as a GitHub App installation instead of a personal login, grant the permissions it needs, and check access with doctor."
reader: "an operator who runs Orbit on a host and wants its GitHub calls to act as a GitHub App"
question: "when do I use a GitHub App, how do I set it up, and how do I switch back?"
---

Run Orbit's `gh` requests to `github.com` as a GitHub App installation, rather than as the host's personal GitHub CLI login. This page covers when to make that switch, how to set it up, how to check it and how to switch back.

## When to use App mode

The default, `github.auth = "gh"`, uses the host's GitHub CLI login or token. Keep it for normal delivery. Choose App mode when you want the host's GitHub calls to act as a GitHub App installation you control. Those calls then appear under the App's bot identity, and the installation's permissions limit what they can do. See [Permissions the App needs](#permissions-the-app-needs) for the grants Orbit uses.

:::caution
App mode currently covers only Orbit's `gh` requests to `github.com`, and it blocks network Git, such as fetching and pushing. Keep delivery and [task publication](/how-to/task-publication/) on `gh`. In a workspace that delivers work, keep `github.auth` at `"gh"`, even when the global setting is `"app"`.
:::

## Create the App

1. Create a GitHub App, or choose one you own, and grant it the permissions in the [table below](#permissions-the-app-needs).
2. Install the App on the account or organization that owns the repositories. Select only the repositories Orbit works on.
3. Generate a private key from the App's settings page, and keep the downloaded file.
4. Note the App's client ID and the numeric ID of its installation. Use one installation per host.

### Permissions the App needs

Grant each permission at the level in its row. A write grant also covers a read. Leaving out an optional permission loses only the feature in its row.

| Permission | Level | Required | Needed for |
|---|---|---|---|
| `metadata` | read | Yes | Every call. GitHub requires it. |
| `contents` | write | Yes | Pushing task branches and evidence refs, deleting merged heads, reading files at a ref, and task publication. |
| `pull_requests` | write | Yes | Opening, editing, labelling, updating and merging pull requests. |
| `checks` | read | Yes | Check runs, suites, annotations, and the status rollup that gates landing. |
| `statuses` | read | Yes | Commit statuses and status contexts in the rollup. |
| `actions` | write | Yes | Reading workflow runs, jobs and logs, and re-running failed jobs. |
| `issues` | write | Yes | Creating task labels. |
| `workflows` | write | Optional | Pushing a branch that changes a file under `.github/workflows/`. |
| `vulnerability_alerts` | read | Optional | The security sweep's Dependabot alerts. |
| `security_events` | read | Optional | The security sweep's code scanning alerts. |
| `secret_scanning_alerts` | read | Optional | The security sweep's secret scanning alerts. |

## Store the private key

Orbit reads the key file when it requests an installation token, then caches the token. The file must meet these rules, or Orbit refuses to use it:

- It holds an RSA private key in PEM form, in PKCS#1 or PKCS#8 format.
- It is a regular file, not a symbolic link.
- You, the user who runs Orbit, own it.
- Group and other users have no access to it.

Give the path as an absolute path or as a path that starts with `~/`. Configuration stores only the path, never the key. Move the downloaded file to `~/.orbit/secrets/github-app.pem`, then make it owner-only:

```bash
chmod 600 ~/.orbit/secrets/github-app.pem
```

## Set the global settings

Only the global `~/.orbit/config.toml` holds the three App settings. A workspace file that overrides one of them stops configuration from loading.

```bash
orbit config set --global machine.github.app.client_id Iv23liEXAMPLE
orbit config set --global machine.github.app.installation_id 12345678
orbit config set --global machine.github.app.private_key ~/.orbit/secrets/github-app.pem
```

Set these before you select App mode. Setting the three settings alone leaves the current mode unchanged.

## Select App mode

```bash
orbit config set --global github.auth app
```

The `--global` flag applies App mode to every workspace on the host that does not set its own mode. Without it, the command selects App mode for the current workspace only. A workspace setting overrides the global mode.

If App mode is selected and any of the three settings is missing, Orbit fails to load its configuration.

## Check access

Run this from a workspace whose `origin` remote is on `github.com`:

```bash
orbit doctor --check github-auth
```

In App mode, the `github-auth` row reads the key and requests a fresh installation token. It reports the App's bot identity, the server clock offset and the repository selection. It then compares the installation's granted permissions with the [table above](#permissions-the-app-needs) and checks that the repository is reachable. The row warns in three cases:

- GitHub refuses the App's credential, or the key file cannot be read. Check the client ID, the key file's path and permissions, and the clock.
- The repository is missing or unreachable. Check the installation ID and the App's repository selection.
- A required permission is missing or below its level. Grant it on the App's installation.

Only `orbit doctor` sends the row's requests. The dashboard's report shows the row as skipped.

## Return to the gh login

In App mode, Orbit does not fall back to the host login: a credential error stops the request. To go back to the host login, set the mode to `"gh"` in the same file that selects App mode:

```bash
orbit config set --global github.auth gh
```

In a workspace that selected App mode itself, run `orbit config set github.auth gh` in that workspace. The three App settings can stay in place. They have no effect unless the mode is `"app"`.

## What the installation token reaches

- Orbit caches the installation token in an owner-only directory under `~/.orbit/`. It refreshes the token when fewer than ten minutes remain before it expires.
- If the network fails briefly, Orbit can reuse a token that has not expired. It never reuses a token that GitHub has rejected.
- Orbit gives the token only to its own `gh` child processes. Agent shells do not receive it. A personal token listed in [`execution.env.pass`](/reference/config/#provider-credentials) does reach agent shells, so review those tokens separately.
