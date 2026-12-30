# Configuration: execution timeouts, environment, filesystem profiles and executors

## Contents

- [Activity wall-clock timeouts](#activity-wall-clock-timeouts)
- [Environment passthrough](#environment-passthrough)
- [Policies and filesystem profiles](#policies-and-filesystem-profiles)
- [Executor definitions](#executor-definitions)
  - [`host_os`: which hosts may run this executor](#host_os-which-hosts-may-run-this-executor)
  - [`auth_probe`: re-admitting a pull-drain provider after auth failures](#auth_probe-re-admitting-a-pull-drain-provider-after-auth-failures)
  - [`inspection_args`: tools for pinned-source inspection runs](#inspection_args-tools-for-pinned-source-inspection-runs)
  - [Shared Cargo-cache sandbox grants](#shared-cargo-cache-sandbox-grants)

## Activity wall-clock timeouts

Set CLI agent activity budgets by exact activity name in
`<workspace>/.orbit/config.toml` (or globally for a host-wide policy):

```toml
[workflow.activity_timeouts]
agent_implement = 28800 # 8 hours; shipped default is 21600 seconds (6 hours)
```

`workflow.activity_timeouts` maps activity names to integer seconds, from `1`
through `43200` (12 hours) inclusive; zero, negative, non-integer and larger
values fail configuration loading, naming the setting. Names are non-empty with
no whitespace. Use the activity name (e.g. `agent_implement`), not a pipeline
step ID or provider name; custom CLI agent activities use the same table.

Unmapped activities keep their declared timeout, including the runner fallback
when it is zero. An empty table overrides nothing. A workspace table replaces
the global one, so copy global entries you want to keep.

The override resolves once per activity step: implementation continuations
and response corrections consume the remaining budget, not a fresh one.

An implementer that declares unfinished work gets at most two fresh sessions
while it makes no observable progress. A session that leaves strictly fewer
`remaining_work` items than the one before it, or adds or modifies a task
artifact, earns another, up to six in all. Each starts only while 15 minutes
of the budget remain.

The step output's `incomplete_continuation` records `rounds`, `max_rounds`,
`max_progress_rounds` and the `refusal`: `rounds_exhausted`, `round_ceiling`,
`wall_clock_exhausted`, `task_terminal` or `task_unavailable`.

An admitted review keeps its `review.minutes` bound ahead of overrides. Restart
long-running Orbit processes after an edit.

The shipped task gate allows 13 hours for child delivery and reserves its
footprint as long: the maximum 12-hour implementation override plus a bounded
1-hour delivery/review tail. The auto pipeline allows 15 hours for the gate
(1-hour admission, 13-hour delivery, 1-hour tail). Child waits and reservation
TTLs admit up to 86400 seconds (24 hours).

Recovery and review activities keep their own declared budgets and do not
enclose implementation. Custom jobs and shorter explicit wait inputs can still
cancel a child earlier; keep enclosing waits and reservation TTLs consistent
with your activity budgets.

```bash
orbit config get workflow.activity_timeouts
orbit config set workflow.activity_timeouts '{ agent_implement = 28800 }'
orbit config show --all
```

## Environment passthrough

Agent subprocesses always start from a **cleared** environment plus the
allowlist; the Orbit process's environment is never inherited (not
configurable). The seeded baseline covers `HOME`, `PATH`, `TMPDIR`, `USER` and
the provider home directories. Credentials are opt-in: add `GITHUB_TOKEN` or a
provider API key explicitly.

The shipped default includes none of `CLAUDE_CODE_OAUTH_TOKEN`,
`ANTHROPIC_API_KEY` or `CODEX_API_KEY`; choose shared `pass` or a global
per-crew `env` mapping for the intended route. See [Provider
credentials](providers.md#provider-credentials) for variable names, Codex
API-key examples, unset-name warnings and service verification.

```toml
[execution.env]
pass = ["HOME", "PATH", "TMPDIR", "USER", "GITHUB_TOKEN"]
```

## Policies and filesystem profiles

A policy defines the filesystem profiles activities run under.

```bash
orbit doctor fs-access <profile> <path>    # dry-run a workspace-relative path against the profile rules
```

Shipped profiles: `reviewer` (reads the workspace, writes nothing),
`pure_compute` (neither reads nor writes the workspace; only for activities
needing no workspace files), `docs_writer` (scoped writes), `implementer`
(workspace writes), `unrestricted`. A read-only activity that opens workspace
files uses `reviewer`.

An activity that omits `fsProfile` falls back to `unrestricted`, so a
read-only activity must declare its profile explicitly.

macOS uses `sandbox-exec`; Linux uses Bubblewrap to enforce allowed writes,
leaving host reads and network available. Other platforms have no backend:
dispatch refuses a shipped agent executor there unless its `spec.sandbox` is
`off`, and Windows runs Orbit inside WSL2. A read-only profile does not mean
network isolation or private host reads. See
[first-run-machine.md](first-run-machine.md) for the Linux prerequisite.

No profile changes Orbit's record boundary: sandboxed runs and plugins
cannot write Orbit's own records (task and run state, settings, approvals,
grants, plugin registrations and the audit log) on either platform, however
broad the profile's workspace writes are.

A sanctioned change is recorded before it is made and refused when it cannot
be recorded; a mutating `orbit` command in a sandboxed run is refused,
naming the replacement tool call when one exists or instructing the operator
to run it outside the run otherwise. Treat that as the boundary holding —
never widen a profile for it.

A sandboxed run is refused at launch when the canonical (symlink-resolved)
path of the global Orbit root (normally `~/.orbit`) exceeds 54 bytes on macOS
or 58 bytes on Linux. Each run's plugin broker socket lives under that root
and must fit `sun_path` (104 bytes on macOS, 108 on Linux, including the
NUL); a socket that does not fit is refused, never relocated to a temporary
directory.

With the default `~/.orbit`, 47 bytes (macOS) or 51 bytes (Linux) remain for
the canonical `$HOME` path. Measure an existing root with
`(cd -P -- "$HOME/.orbit" && printf '%s' "$(pwd -P)" | wc -c)` (substitute
`<short-path>` for `"$HOME/.orbit"` when checking a `--root` layout).

Remedy: shorten the canonical `$HOME` path for the default split-root
`~/.orbit` layout, or use a single-root pinned layout with
`--root <short-path>` and restart the Orbit processes. Do not set `ORBIT_ROOT`
as a remedy: `--workspace`, `orbit web serve` and `orbit init` ignore it,
detached split-root workers strip it, and without `--workspace` it replaces
workspace discovery.

On Linux, compiling the sandbox reads `/proc/self/mountinfo` and refuses the
run when a masked file or directory — or a mount inside it — is also
reachable through another mount, including a bind the sandbox plan itself
would create. The refusal names the masked target and the alias path.

Remedy: remove or rework the other mount; never weaken the mask.

These launch refusals are separate from sandbox readiness: diagnose a launch
refusal from the cause it names. In `orbit doctor providers --json`,
`sandbox_ready` and `sandbox_readiness_detail` report the Bubblewrap probe
for Linux (`linux-bwrap`) executors only and are `null` for
`macos-sandbox-exec`, `off` and `unspecified`.

## Executor definitions

Four executor settings decide whether a crew can run on a host and how it
recovers. They live in the installed executor definition (YAML, beside
`sandbox` and `model_flag`), not `config.toml`, so `orbit config` never shows
them; edit the installed definition. Reseeding keeps operator-set values and
only fills omitted fields; custom executors outside the shipped set are never
rewritten.

### `host_os`: which hosts may run this executor

A non-empty subset of `linux`, `macos` and `windows`; an empty list or other
name is refused at load. Omitted or null runs on every host; no shipped
executor pins it.

```yaml
spec:
  host_os:
    - macos
```

A task's effective OS requirement is its `os:` tags intersected with its
assigned crew's executor `host_os`. An empty intersection is refused at task
create or update, and an explicit crew this host cannot run stays assigned and
waits rather than being redrawn.

Verify with `orbit doctor providers`: an executor whose `host_os` excludes
this host reports `unsupported on this OS`, even when its binary is absent
(`not installed` is only for a runnable executor whose command is missing),
and full `orbit doctor` agrees. Waiting tasks name the mismatch
(`host_os_mismatch`); filter candidacy with
`orbit task list --runs-on linux|macos|windows`.

### `auth_probe`: re-admitting a pull-drain provider after auth failures

Only a pull drain's auth-excluded providers are probed: never at drain start,
for healthy crews, after the window closes, or for capacity or refusal
exclusions. The first attempt is due ten minutes after the failed leaf, then
backs off (twenty, then thirty minutes, capped).

A pass re-admits that provider account's crews within the window and clears no
other exclusion; a crew on its own account is excluded, probed and re-admitted
alone. Without a probe the exclusion lasts the whole window: re-login and start
a new drain. Only one provider's shipped definition declares one.

Opt in by adding the declaration to the installed definition and starting a
drain. The probe reuses the executor's resolved command, replaces the activity
argv with `args`, and requires exit zero plus a marker line on stdout;
`timeout_seconds` is 1–120.

Verify with `orbit doctor` (`provider-auth:<provider>`, or
`provider-auth:<provider>/<crew>` for a crew account) and `orbit run show
<drain>`: both name the account, exclusion time, re-login hint and next probe
time. Doctor reads the record and calls no provider.

### `inspection_args`: tools for pinned-source inspection runs

Arguments appended to the executor's argv for an inspection run (task pilot,
escalation triage) so the CLI's own file-read and shell tools work unattended.
An empty list means the static `args` already enable them; omitting it means
no known inspection surface. Inspection draws skip crews without it, and an
explicit crew without it fails before launch with
`InspectionToolsUnavailable`. The `reviewer` filesystem profile, not these
arguments, enforces read-only.

Two shipped definitions declare it (an empty list for one, feature flags for
the other). Declare it on the installed definition once the CLI's native tools
work non-interactively under `reviewer`; an installed omission takes the
shipped default of the same name, while a set value wins.

### Shared Cargo-cache sandbox grants

Both OS sandboxes let workers share one Cargo cache: registry, git checkouts
and download locks under `$CARGO_HOME` are read-write, `bin` is read and
execute only, credentials are read-denied, and the cache root is read-only.
`$CARGO_HOME` is the child's variable when `[execution.env].pass` names it,
else `~/.cargo`.

No executor field controls this: the grant applies only to profiles that
already grant some write (`implementer`, `unrestricted`, `docs_writer`, …),
never to read-only `reviewer` or `pure_compute`. On Linux a cache path missing
on the host is skipped, not created.

For a non-default cache location, pass it through `[execution.env].pass`; to
change what a worker may write, change the activity's filesystem profile, not
the executor. Dry-run a path with `orbit doctor fs-access <profile> <path>`.

`$CARGO_HOME/advisory-dbs` stays read-only: only `registry`, `git` and the
two `.package-cache*` locks are writable. A bare `cargo deny check` therefore
locks the default database and fails inside every sandboxed worker with an
exclusive-lock error on `$CARGO_HOME/advisory-dbs/db.lock`.

For a profile that already grants some write, dispatch creates a per-run
writable directory under the run's scratch dir and injects `CARGO_DENY_DB_PATH`
pointing at it. A read-only profile (`reviewer`, `pure_compute`) receives no
injection, so a deny check there still fails closed.

cargo-deny never reads `CARGO_DENY_DB_PATH` itself: the repository's deny
runner must write its value into `[advisories] db-path` of a temporary config
passed with `--config`. When the variable is unset (unsandboxed runs, CI),
fall back to another writable directory, for example under `target/`, instead
of the default cache:

```bash
db_path="${CARGO_DENY_DB_PATH:-$PWD/target/cargo-deny-advisory-db}"
mkdir -p "$db_path"
tmp_cfg="$(mktemp -d)/deny.toml"
DB_PATH="$db_path" awk '
  /^\[advisories\]/ { print; print "db-path = \"" ENVIRON["DB_PATH"] "\""; in_advisories = 1; next }
  /^\[/ { in_advisories = 0 }
  in_advisories && /^[[:space:]]*db-path[[:space:]]*=/ { next }
  { print }
' deny.toml > "$tmp_cfg"
cargo deny --config "$tmp_cfg" check
```
