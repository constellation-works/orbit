# Plugins: backends

## Contents

- [Backends](#backends)
- [Python backends with dependencies](#python-backends-with-dependencies)
- [Backends built from source](#backends-built-from-source)

## Backends

| `backend.type` | How Orbit runs it |
|---|---|
| `exec` | One process per call: `{"schema_version":1,"tool":…,"input":…,"context":{…}}` on stdin, `{"ok":true,"output":…}` or `{"ok":false,"error":{…}}` on stdout. Non-zero exit, non-JSON stdout, or output failing `output_schema` is a tool error, never a partial result. |
| `mcp` | A shipped stdio MCP server, spawned once per caller context per runtime process (another workspace or allowed-tools intersection gets its own child). Its tools/list must match the manifest or startup is refused, naming the tool; each `<ns>.<verb>` is proxied as tools/call. A crashed or unresponsive server is a tool error within `backend.timeout_ms`; the next call respawns it. |

## Python backends with dependencies

The scaffold's backend is stdlib-only. For third-party packages, ship a uv
project inside the plugin root (nothing outside `.orbit-plugin/` is
installed); uv builds the environment in plugin state on first call. Never
commit a virtualenv: it symlinks its interpreter, and `plugin add` refuses a
tree with a symbolic link.

```text
my-plugin/
  .orbit-plugin/
    plugin.yaml
    pyproject.toml     # [project] dependencies; [tool.uv] package = false
    uv.lock            # committed: pins every dependency
    .python-version    # optional: an interpreter uv may download into plugin state
    backend/main.py
    bin/my-plugin      # the shim below, executable
```

```yaml
spec:
  requires:
    programs: [uv]
  backend:
    type: exec
    command: bin/my-plugin
    timeout_ms: 60000        # the first call installs the environment
  permissions:
    fs:
      write: ["{{plugin_state}}"]
    network: any             # the first sync downloads the locked wheels
```

```sh
#!/bin/sh
set -eu
state="${ORBIT_PLUGIN_STATE:?ORBIT_PLUGIN_STATE is not set}"
export UV_PROJECT_ENVIRONMENT="$state/venv"
export UV_CACHE_DIR="$state/uv-cache"
export UV_PYTHON_INSTALL_DIR="$state/uv-python"
export UV_PYTHON_BIN_DIR="$state/uv-python/bin"
unset PYTHONPYCACHEPREFIX
export PYTHONDONTWRITEBYTECODE=1     # the plugin root is read-only
export TMPDIR="$state/tmp"
mkdir -p "$TMPDIR"
exec uv run --frozen --exact --no-dev --quiet --project "$ORBIT_PLUGIN_ROOT" \
  python "$ORBIT_PLUGIN_ROOT/backend/main.py"
```

Enable with `orbit plugin enable my-plugin --grant fs,network`; certify with
`orbit plugin test ./my-plugin --grant network`. `uv` is resolved from `PATH`
at enable and granted at that path (`orbit plugin show` lists it under
Programs; `orbit plugin doctor` reports it gone). No other grant or sandbox
exception is needed.

All writes land under `{{plugin_state}}`. On Linux, Landlock refuses some
reads uv skips (user config under `$HOME`, some `/proc/self` files). Do not
set `UV_NO_CONFIG=1`: uv would ignore `.python-version`. Under Landlock the
interpreter must be readable: a system Python or one uv downloaded into plugin
state, not one under `$HOME` (such as pyenv's). On such a host add
`export UV_PYTHON_PREFERENCE=only-managed` to the shim.

**Network.** The first call downloads the locked wheels (and the interpreter
if `.python-version` names one the host lacks); the first call after a
lockfile change downloads what it added. Both need `network: any` and the
`network` grant, or a cold call fails with a uv connection error. Warm calls
open no connection. Wheels shipped in the tree via `[tool.uv.sources]` path
entries need no network.

**Cost.** On one Linux host with Orbit 0.24.0, `orbit <ns> <verb>` took:

| Call | Time |
|---|---|
| Cold, 11 wheels (19 MB) into an empty state directory | about 0.45 s |
| Cold, also downloading a CPython | about 2 s |
| Warm | 0.14–0.15 s |
| The same environment's `python` without uv | 0.11–0.12 s |

`--offline` and `--no-sync` save nothing; `--offline` breaks the cold call.
Concurrent cold calls are safe (uv locks cache and environment).

**Upgrades.** The environment is not installed; each call's
`uv run --frozen --exact` syncs it to the installed `uv.lock`, so the call
after `orbit plugin upgrade` adds, upgrades and removes packages to match.

Disable Python
bytecode caching as the shim does: a shared `PYTHONPYCACHEPREFIX` can reuse
stale bytecode when old and new source share size and second-resolution
timestamp. The manifest digest covers `plugin.yaml` only, so a lockfile-only
upgrade reports permissions unchanged and keeps the grants.

Review the lock diff
before upgrading: it is new code, though not a new permission.
`orbit plugin remove --purge-state` deletes environment and cache with the
rest of plugin state.

## Backends built from source

Prefer a prebuilt archive pinned by digest. A plugin that cannot publish one
per platform can declare `spec.build`; Orbit builds on the installing host:

```yaml
spec:
  backend:
    type: exec
    command: bin/orbit-graph            # produced by the build
  build:
    programs: [cargo]                   # resolved from PATH and shown at consent
    fetch: [cargo, fetch, --locked]     # optional; the only phase with network; Linux only
    command: [cargo, build, --release, --offline, --locked, --target-dir, "{{build_dir}}/target"]
    outputs:
      - from: target/release/orbit-graph   # relative to {{build_dir}}
        to: bin/orbit-graph                # relative to the plugin root
    timeout_ms: 1200000                    # per phase; at most 3600000
```

`fetch` and `command` are argv arrays, never shell-run. `{{build_dir}}` is the
only template; `fetch[0]` and `command[0]` must be in `programs`.

**Which sources build.** Only `git+<url>#<full commit id>` (40 or 64 hex
characters). Orbit fetches and verifies that commit and drops `.git` first.
Any other source with `spec.build` (directory, branch, tag, archive) installs
only when every declared output is already in the tree, so a release archive
can carry the same manifest prebuilt.

**Consent.** `orbit plugin add <git+url#commit> --allow-build` or
`orbit plugin upgrade <ns> <git+url#commit> --allow-build`. Without the flag
the install is refused with `build_consent_required`, printing the plan:

- the source and commit;
- the `fetch` and `command` argv;
- the resolved programs and toolchain roots;
- each phase's network policy;
- the limits and outputs.

With it, Orbit prints the plan to stderr and builds. Consent covers one
command; every upgrade and `--force` reinstall needs the flag again. It never
comes from a pin, config key, environment variable or MCP tool. A managed run
(`ORBIT_RUN_ID`, `ORBIT_MANAGED_RUN_CONTEXT`), plugin backend child or Orbit
agent sandbox passing it is refused with `build_consent_unavailable`.
Routines, auto-tasks and jobs cannot start a build.

**The sandbox.** Each phase runs under a deny-by-default build profile.

| | Linux: `linux-bwrap-build-v1` | macOS: `macos-sandbox-build-v1` |
|---|---|---|
| Mechanism | Bubblewrap with a constructed root | `sandbox-exec`, `(deny default)` |
| Readable | system runtime, declared programs and their toolchain roots, build directory | same |
| Writable | build directory only | same |
| Network | none in `command`; in `fetch`, TCP to port 443 only, through Landlock (ABI 4 or later) | none; no `fetch` phase |

Credential paths under a toolchain root stay unreadable on both.

macOS has no pid namespace, so a fetch process leaving its process group
could keep network; a manifest declaring `fetch` is refused there with
`build_fetch_unsupported_on_macos` before anything runs, with or without
`--allow-build`. A `fetch`-free build (vendored or offline dependencies) runs
on macOS; otherwise build on Linux or use a prebuilt archive.

The environment starts empty, then gets:

- `PATH`: the programs' directories and a consented toolchain's `bin`, then
  `/usr/bin:/bin`;
- `HOME` and `TMPDIR` inside the build directory;
- `LANG=C.UTF-8`, `TZ=UTC`;
- `SOURCE_DATE_EPOCH`, set to the commit time;
- `ORBIT_BUILD_DIR`, `ORBIT_BUILD_SRC`, `ORBIT_BUILD_PHASE`;
- toolchain locators such as `RUSTUP_HOME`, only when inside a consented root.

Tokens and agent sockets (`GH_TOKEN`, `SSH_AUTH_SOCK`, `AWS_*` and similar)
are never passed.

Limits:

- each phase is killed with its process group at `timeout_ms`;
- build directory capped at 8 GiB;
- log capped at 1 MiB (head and tail kept), at
  `~/.orbit/state/plugin-builds/<ns>/build.log`;
- core dumps off.

The build fails, installing nothing, without:

- Bubblewrap, or Landlock ABI 4 for a `fetch` phase, on Linux;
- `sandbox-exec` on macOS.

**What is installed.** Only the declared outputs, copied into the verified
commit's tree. Each must be a regular file with a single hard link and no
symbolic link on its path, must not replace a file the commit ships, and gets
mode 0755 or 0644. The install records:

- an artifact digest (`sha256:…` over each output's path, mode and hash);
- the consent: when, which OS user, which Orbit version;
- the profile and argv that ran.

A copy sits beside the grant witness; if they disagree the row registers
inactive at load.

**Pins never build.** A pin may name `source: git+<url>#<commit>` and
`artifact_digest: sha256:<hex>` (only on such a source). `orbit plugin sync`
never builds: a missing plugin whose source would build is reported
unsatisfied, naming `orbit plugin add <source> --allow-build`. An installed
build whose commit or digest differs from the pin is reported, never rebuilt.

At
`add|upgrade --allow-build`, if this workspace pins an `artifact_digest`, a
build producing a different one is refused, showing both. A pin several hosts
must satisfy needs a reproducible build or a prebuilt archive.

**Inspecting a built plugin.** `orbit plugin show <ns>` prints build source,
commit, argv, profile, consent and artifact digest. `orbit plugin doctor`
gives each built plugin an informational row and `orbit doctor --check plugin-builds`
reports the same findings; both report:

- installed outputs no longer matching the recorded digest;
- a pin naming another commit or digest;
- a gone program or toolchain root (blocks only the next build);
- a `.build-*` directory no running build owns.

Doctor never builds or contacts the source. `orbit plugin remove` deletes the
build record, its witness and the build log.
