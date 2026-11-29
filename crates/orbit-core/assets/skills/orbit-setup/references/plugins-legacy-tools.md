# Plugins: legacy external tools

## Contents

- [Migrating an existing external tool](#migrating-an-existing-external-tool)
- [Managing legacy external tools](#managing-legacy-external-tools)

## Migrating an existing external tool

The older form — one executable plus one `*.orbit-tool.yaml` sidecar per tool,
registered with `orbit tool add` — keeps working unchanged. To move a set of
sidecars onto one manifest:

```bash
orbit plugin migrate ./bin/my-tool --version 0.1.0 --out-dir ./my-plugin
orbit plugin validate ./my-plugin
```

Review the generated manifest before installing: migration cannot tell
which tools are read-only, so it marks every tool `mutating`. Nor can it
prove first-party provenance, so an old `orbit.graph.recommend` sidecar
yields namespace `graph`, no `publisher` or `origin`, and a `graph.recommend`
tool. A local directory's Git remote is never proof of origin.

The reserved `orbit.graph.*` namespace
requires adding
`publisher: constellation-works` and `origin: orbit` and distributing through
a verified `git+https://github.com/constellation-works/...` source; the other
trusted path is a manifest digest bundled into an Orbit release.

## Managing legacy external tools

Sidecar tools keep their own controls. These commands manage per-tool
stored rows and never grant plugin permissions: grants come only from
`orbit plugin enable --grant …` (see
[Permissions and grants](plugins-permissions.md#permissions-and-grants)); `orbit tool enable` /
`orbit tool disable` record none.

A plugin tool `inactive` for a missing
grant needs that plugin grant; a tool toggle cannot fix it (see
[When a plugin is not serving its tools](plugins-certify.md#when-a-plugin-is-not-serving-its-tools)).
Nor is a tool toggle a plugin switch: switching a plugin off in one workspace
is `orbit plugin disable <ns> --scope workspace` (see [Switching a
plugin off in one workspace](plugins-install.md#switching-a-plugin-off-in-one-workspace)).

```bash
orbit tool add ./bin/my-tool --description "What it does"
orbit tool list
orbit tool list --all
orbit tool show my-tool
orbit tool run my-tool --input '{}'
orbit tool run my-tool --dry-run --input '{}'
orbit tool disable my-tool
orbit tool enable my-tool
orbit tool remove my-tool
orbit tool doctor
```

- `add <PATH> [--name] [--description] [--manifest]` registers the existing
  executable at `PATH`, enabled. Name: `--name`, else the sidecar manifest
  name, else the filename stem. Description: non-empty `--description`, else
  the manifest's, else empty; `list` and `show` append the external-tool
  runtime contract to it.

  `--manifest` names an explicit sidecar; otherwise
  a sibling `<stem>.orbit-tool.yaml` (or `.yml`, `.json`) is used when
  present. A name that would overwrite a built-in tool is refused.
- `list` shows registered tools; `list --all` adds inactive tools hidden from the
  default agent surface. `STATUS` reads `inactive` when not active,
  `disabled` when not enabled, else `active`. A stored external counts as
  active, so a disabled one reads `disabled`.
- `show <name>` prints name, description, built-in flag, status and
  parameters, including for a disabled external.
- `run <name>` executes; `--dry-run` checks admission and required parameters
  without executing. A disabled external is absent from the executable
  registry, so both report not found; a disabled built-in or plugin-registered
  tool stays registered and refuses naming `orbit tool enable <name>`.
- `disable <name>` / `enable <name>` is a per-tool override effective from
  the next command. Disabling blocks `run` for any tool with a stored row,
  plugin-registered included, and drops it from MCP `tools/list`; a stored
  external loads only while enabled. It stays listed: `list` reads
  `disabled`, `show` inspects it, `doctor` warns. Built-in tools can be
  disabled.

  Enabling or
  disabling an inactive tool already in that state is refused as a no-op.
- `remove <name>` deletes only the stored row, never the executable, sidecar
  or a plugin. It refuses built-in tools (disable them instead) and reports an
  unknown name as not found. An absent row reads as enabled, so removing a
  disabled plugin-registered row re-enables that tool.
- `doctor` is read-only and runs no tool. One row per tool: warning if
  disabled, warning if the description is missing, error if the stored
  executable is missing, else ok. An external added without a description
  still has the appended runtime contract, so it reports ok.

Verify a legacy external tool without touching live state:

1. `orbit tool add` a throwaway executable with a description; expect
   `Added tool …`.
2. `orbit tool list` and `orbit tool show <name>` report it `active` with the
   expected description and parameters; `orbit tool list --all` adds the
   hidden inactive entries.
3. `orbit tool run <name> --dry-run --input '{}'` reports admission without
   executing; a real `orbit tool run <name>` executes.
4. `orbit tool doctor` reports the tool ok.
5. `orbit tool disable <name>`, then confirm `list` reads `disabled`, `run`
   reports it as not found, and `doctor` warns it is disabled.
6. `orbit tool enable <name>`, then confirm `list` reads `active` again.
7. `orbit tool remove <name>`, then confirm it is gone from `list`.
