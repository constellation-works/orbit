# Task publication: binding, source transfer and the weekly routine

## Contents

- [Bind an owned workspace](#bind-an-owned-workspace)
  - [Share one repository across workspaces](#share-one-repository-across-workspaces)
- [Transfer the source repository](#transfer-the-source-repository)
- [Authenticate unattended HTTPS publication](#authenticate-unattended-https-publication)
- [Weekly publication routine](#weekly-publication-routine)

Publication writes a validated task snapshot to a **Git repository dedicated
to task publication**, which several workspaces may share, each on its own
branch (below), for offline inspection and deliberate recovery. It does not
replicate a live store, transfer ownership, ship source code or mark tasks
done; publishing tasks and pushing an implementation branch are separate.

These are CLI administration operations on the intended host, not advertised
task MCP tools. Apply the authority rules in
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md) first.

## Bind an owned workspace

Prerequisites: initialized machine identity, a registered owner checkout with
a portable source Git remote, Git access to a separate publication
repository, and an explicit choice of its visibility and access. Orbit
neither creates the hosted repository nor enforces its privacy (output labels
privacy `operator-managed`). Task prose and attachments may be sensitive.

From the selected owner checkout:

```bash
orbit workspace show
orbit config get machine.id
orbit workspace publication bind --remote <publication-git-url> --publication-id <lineage-id>
orbit workspace publication show --json
```

The branch defaults to `main`; `--branch <name>` also accepts an ordinary
`refs/heads/*` ref. The opaque publication ID names the lineage and must be
unique on this machine. Binding is owner-local registry metadata, not a
config file to copy between hosts: workspace ID, source remote fingerprint,
authority machine ID, publication remote/branch, and the last successful
snapshot generation/commit if any.

Start from an absent branch for this lineage; an ordinary README/source
commit already on the bound branch is no valid publication envelope and is
refused, never adopted or overwritten.

### Share one repository across workspaces

A lineage is scoped to its bound branch, not the repository. Workspaces may
bind the same `--remote` with a distinct `--branch` (e.g.
`--branch ws/<workspace-name>`) and a distinct `--publication-id`:

```bash
# From workspace A's owner checkout:
orbit workspace publication bind --remote <publication-git-url> --publication-id pub_a --branch ws/a
# From workspace B's owner checkout, same remote:
orbit workspace publication bind --remote <publication-git-url> --publication-id pub_b --branch ws/b
```

Each lineage's first publish creates generation 1 on its own branch
(fast-forward compare-and-swap succeeding only while that ref is absent),
even when other workspaces' branches exist; those are never read, written or
validated, and their tips do not move. If the bound branch exists without
this lineage's valid envelope (foreign content, or a different publication
ID, workspace or authority), publishing refuses as an authority conflict and
changes nothing remotely.

There is deliberately no repo-wide guard against a foreign repository (e.g. a
non-publication default branch with source commits): it would mean inspecting
branches outside the lineage. The bound branch is the unit of trust: absent is
safe to create; present must already be this lineage's envelope.

Still keep the repository private and dedicated: task content may be sensitive,
and anyone with write access could create a bound branch first and block (or,
with matching identity facts, impersonate) a lineage.

Refused remotes: credentials in a URL, a local path, a checkout-local alias
such as `origin`, and a remote equivalent to the source repository. Use the
explicit HTTPS askpass bridge below or unattended SSH authentication. `bind`
establishes the binding; `rebind` explicitly replaces lineage with the same
flags. Never use rebind as an automatic conflict-recovery retry.

```bash
orbit workspace publication remove --confirm
```

Remove deletes only the local binding and last-success record, not the
publication repository or published history.

## Transfer the source repository

After a repository transfer, run
`orbit workspace source-remote rebind --remote <new-source-url>` on the
declared owner; it updates the registered source and task-registry pairing in
one audited command. Pairing comparisons normalize raw URLs to portable
host/owner/repository identity: SSH and HTTPS spellings compare equal; a
different owner or repository needs the explicit rebind. No store edits or
data migration are needed.

A publication binding blocks a source identity change. Save `orbit workspace
publication show --json`, remove the binding with `orbit workspace publication
remove --confirm`, preview the source rebind with `--dry-run --json`, then apply
without `--dry-run`. Update Git `origin` separately.

If publication was configured before the move, restore it after the source
rebind and Git-origin update with the reviewed publication remote, a new
publication ID and a branch absent from that repository:

```bash
orbit workspace publication bind \
  --remote "<reviewed-publication-remote>" \
  --publication-id "<new-publication-id>" \
  --branch "<unused-publication-branch>"
orbit workspace publication show --json
```

`bind` creates the missing binding after removal. Use `rebind` only when an
existing binding is present and you intend to replace its lineage. Old
snapshots keep their original source identity; the new binding has no
last-success metadata.

For a transfer done by an older Orbit version, repeat
`orbit workspace source-remote rebind --remote <registered-source-url>`; it
reconciles a stale task pairing even when the source reports `unchanged`.
Registration is saved before the pairing; if the pairing write fails or is
interrupted, repeat the command. `--dry-run` leaves both pairings untouched.

## Authenticate unattended HTTPS publication

Publication ignores system and global Git configuration, including helpers from
`gh auth setup-git`. The supported HTTPS path is an explicit `GIT_ASKPASS`
executable. Orbit passes through `GIT_ASKPASS`, `PATH`, `HOME`,
`XDG_CONFIG_HOME`, `GH_CONFIG_DIR`, `GH_TOKEN` and `GITHUB_TOKEN` when set, so
the bridge can use the service account's GitHub CLI authentication.

SSH can instead use `SSH_AUTH_SOCK`, `GIT_SSH` or `GIT_SSH_COMMAND` and the
account's SSH configuration. Orbit sets `GIT_TERMINAL_PROMPT=0` and
`GCM_INTERACTIVE=never`; neither path may need a TTY or unlock prompt.

For GitHub HTTPS, authenticate `gh` once as the account running Orbit, with
write access to the publication repository. Replace `OWNER/WORKSPACE-tasks`
with your empty repository. If already bound, verify the remote with
`orbit workspace publication show` and skip `bind`:

```sh
orbit workspace publication bind \
  --remote https://github.com/OWNER/WORKSPACE-tasks.git \
  --publication-id pub_my_tasks
gh auth login --hostname github.com
gh auth status --hostname github.com
mkdir -p "$HOME/.local/libexec"
cat > "$HOME/.local/libexec/orbit-publication-askpass" <<'ASKPASS'
#!/bin/sh
case "$1" in
  *"Username for 'https://github.com'"*) printf '%s\n' x-access-token ;;
  *"Password for 'https://x-access-token@github.com'"*)
    exec gh auth token --hostname github.com ;;
  *) exit 1 ;;
esac
ASKPASS
chmod 700 "$HOME/.local/libexec/orbit-publication-askpass"
export GIT_ASKPASS="$HOME/.local/libexec/orbit-publication-askpass"
export LC_ALL=C
orbit task publication publish
orbit task publication status
```

The bridge holds no token and sends it only through Git's credential pipe.
Keep credentials out of URLs, arguments and diagnostics; no shell tracing in
the bridge. It answers only `github.com` prompts; use a separate host-scoped
bridge for another provider. Publication disables Git tracing and withholds
transport stderr, where helpers and servers can echo credentials. Diagnose a
transport failure via `gh auth status`, repository access and the service
environment.

For a clock-tick/systemd run, keep the bridge at its persistent absolute path
and set `GIT_ASKPASS` and `LC_ALL=C` in the **Orbit service's** environment,
not just a shell, e.g. a user-service drop-in:

```ini
[Service]
Environment=GIT_ASKPASS=%h/.local/libexec/orbit-publication-askpass
Environment=LC_ALL=C
```

Reload and restart the service after the drop-in. Its `PATH` must include
`gh` (or use an absolute path in the bridge), and its `HOME`/`GH_CONFIG_DIR`
and credential store must be reachable without an interactive keyring
unlock. Provision any token variable through the service's private
credential mechanism, never in a unit file or command line. Verify `publish`
and `status` from that service account/environment with stdin closed before
relying on a scheduled run.

## Weekly publication routine

`orbit workspace init` seeds `task-publication-<workspace>` disabled;
`orbit workspace sync` adds it disabled to existing workspaces and preserves
locally modified routines. Publishing task prose remotely is an operator
decision: review the bound repository, credentials and attachment policy
first.

The operator enables it with `orbit routine enable task-publication-<workspace>`,
copying the name from `orbit routine list` (add `--workspace <name>` from
another checkout). The command is operator-only (agent sessions are refused)
and audited. Do not hand-edit `enabled` in
`task_publication.yaml` under `.orbit/routines/`; that skips the operator check and
audit row. Then check `orbit routine list`.

It runs Sunday 04:47 host-local (`47 4 * * 0`), `missed_run: skip`, `overlap:
forbid`, targeting `job:task_publication_pipeline`, whose deterministic
`task_publication` activity publishes only its runtime's own workspace with the
same publisher and last-success bookkeeping as `orbit task publication publish`.
Replicas list it as owner-only and never fire it.

An unbound workspace succeeds with `skipped: publication_unbound`; unchanged
content records `status: unchanged` without a commit. Authority conflicts and
authentication failures fail the run with the publisher's error and a redacted
remote URL.

```bash
orbit run job task_publication_pipeline --wait
```

The routine always omits attachments (manual `--attachments omit`); to
publish them, run `orbit task publication
publish --attachments include` by hand. Manual publication keeps its own CLI
flags and default `fail` policy. For unattended credentials, configure the
clock service environment as [described above](#authenticate-unattended-https-publication).
