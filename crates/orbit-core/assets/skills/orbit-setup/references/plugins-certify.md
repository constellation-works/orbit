# Plugins: certifying and serving

## Contents

- [Certifying a plugin for this Orbit](#certifying-a-plugin-for-this-orbit)
- [When a plugin is not serving its tools](#when-a-plugin-is-not-serving-its-tools)

## Certifying a plugin for this Orbit

```bash
orbit plugin scaffold demo            # creates ./demo/.orbit-plugin with backend, tool, panel, skill, goldens
orbit plugin scaffold demo --dir /path/to/demo # choose an explicit output directory
orbit plugin validate ./demo --render # manifest plus effective profile/env
orbit plugin test ./demo              # run its goldens through the real protocol
orbit plugin test ./demo --fixture-config ./fixture-config.json # explicit fixture keys over defaults
orbit plugin test ./demo --case status_reports_ready
orbit plugin test ./demo --update-goldens
```

`orbit plugin test` runs each `spec.tests` golden (`{name, tool, input, secrets, expect}`)
in a temp workspace: `expect.output` must match exactly, or `expect.error: {code: ...}` the
backend code. An `input` the tool's `input_schema` refuses is refused before the backend starts,
with code `invalid_input` (not retryable, no detail): expect it with
`expect.error: {code: invalid_input}`. `input` and `expect.output` strings substitute `{{workspace}}` and
`{{plugin_root}}`.

A case's optional
`secrets: {<name>: <value>}` supplies declared secrets, delivered at version `fixture`; omitted
ones are unset, and host secrets are never read. A failing case exits non-zero, naming it.
`--case <name>` runs one case without certifying; `--update-goldens` rewrites mismatched
output expectations.

Config is `spec.config.defaults` overlaid with the JSON object in
`--fixture-config <file>` (plugin keys, no `plugins` or namespace wrapper), validated
against the plugin schema before any backend starts. `--fixture-config` strings substitute
`{{workspace}}` and `{{plugin_root}}`; manifest defaults pass through unchanged.

The backend and `{{config.<key>}}` templates get that
merged section (e.g. `{"root":"{{workspace}}/fixture-state","limit":2}` for disposable
state). Markers inside a manifest default stay literal.
Caller global/workspace `[plugins.<ns>]` settings are always excluded, even with
`--workspace`, `--grant` or `--accept-requested`.

A fixture-config run does not record
certification of the installed plugin's default suite.

No conformance mode uses caller configuration. To check installed settings, run
`orbit plugin validate <dir> --render` (resolved roots and admitted environment, no
backend); a real tool call is separate, under normal grants and audit. Never use
conformance as a live-data smoke test.

`{{workspace}}` and `{{plugin_state}}` render inside disposable roots, which do **not**
isolate data paths: absolute paths in defaults or fixtures, explicit permissions,
`env_pass` and an unconfined backend can reach external state or credentials when
consented. Use only sentinel data and model stubs in disposable directories; never
dispatch a real credentialed model to reproduce an isolation defect.

The command refuses, printing the requested grant set, when the manifest asks for an
unconfined backend (`backend.sandbox: none`), an `fs.write` root or `fs.write_files` file
resolving outside the temp workspace, `network: any`, or any `env_pass` variable.

A write root
or file is judged where it lands after rendering (manifest defaults plus explicit fixture
overrides, relative paths resolved
against the plugin directory), so a `{{config.<key>}}` default or `../` path naming a host
directory needs consent like an absolute one.

Re-run with `--accept-requested` to
test under the requested profile, or `--grant` with the `orbit plugin
enable --grant` names (`fs`, `network`, `env_pass`, `orbit_tools`, `unsandboxed`, `agent_tools`),
naming each request. Either flag applies to this run only and records no host grant;
`orbit plugin enable --grant` still authorizes the installed plugin.

Inside another Seatbelt sandbox (such as a macOS Orbit worker's), `sandbox-exec` cannot apply
the backend's profile (exit 71, `sandbox_apply: Operation not permitted`); the backend is never
started with weaker containment.

Run there as a required validation gate with
`ORBIT_VALIDATION_SUMMARY=<file>`, `ORBIT_VALIDATION_GATE='<the gate as configured>'` and
`ORBIT_VALIDATION_BASE=<delivery base>`: every case reports `deferred` with a
`SKIP: sandbox-exec cannot apply a profile:` line, the command exits 0 and writes the summary,
and the implementer hands it off as a deferred sandbox validation. The claim host reruns the
gate outside the worker sandbox; that run is the evidence.

Without a summary, or with
`ORBIT_REQUIRE_SANDBOX_EXEC=1`, the command fails with `[validation_route_unavailable]` and runs
no case. A deferred run certifies nothing.

A passing run records this Orbit's version on the installed plugin; `orbit plugin show <ns>` prints `Certified for: <version>`.
It is written only when the tested directory is the installed one (same manifest digest);
reinstalling a changed manifest drops it.

`orbit plugin scaffold <namespace>` creates `./<namespace>/.orbit-plugin/` in the current
directory, or `<path>/.orbit-plugin/` with `--dir <path>`.
`orbit plugin migrate --out-dir <dir>` writes `<dir>/.orbit-plugin/plugin.yaml`. Installation
refuses sources in the current workspace checkout but allows valid sources in sibling checkouts
to be installed from their canonical manifest directories. For current-checkout sources, move
the scaffold outside or give `--dir` an external path.

`orbit plugin validate <dir> --render` projects a real call's sandbox profile and child
environment, including the program-link directory on `PATH` for a granted program. It
touches no links and starts no backend. Output keeps environment names and non-sensitive
values and redacts credentials; real calls still receive the admitted values.

In a registered workspace it renders for that
workspace; elsewhere it uses host config and initializes nothing. Pass global
`--workspace <selector>` for workspace config or another registered checkout.

## When a plugin is not serving its tools

```bash
orbit plugin doctor
```

One row per plugin naming the step to make it active, plus a row per dangling skill link
and per unset declared secret (see [Secrets](plugins-permissions.md#secrets)):

| Status | What it means |
|---|---|
| `active` | Installed, enabled, serving its tools. |
| `disabled` | Not enabled on the host (`orbit plugin enable <ns>`), or switched off in this workspace (`orbit plugin enable <ns> --scope workspace`). `list` and `show` print the host state and which. `doctor` does not count a workspace toggle as a problem. |
| `missing` | Pinned by this checkout, not installed here: `orbit plugin sync`. |
| `inactive` | Enabled but refused at load: the manifest no longer loads, its `requires.orbit`/`requires.host_api` fails here, its namespace collides, a shipped definition breaks the rules above, or its `[plugins.<ns>]` config fails its schema. `orbit plugin show <ns>` names the reason. |

A plugin fails closed alone: one broken plugin never takes down the built-in tools, the
runtime, or another plugin.
