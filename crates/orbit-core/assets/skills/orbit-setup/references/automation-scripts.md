# Automation: workspace scripts

## Contents

- [Workspace scripts](#workspace-scripts)
  - [Grants](#grants)
  - [Grant states](#grant-states)
  - [Grant requests](#grant-requests)
  - [Verify a grant](#verify-a-grant)

## Workspace scripts

A workspace script is a program a job step runs as `target: script:<name>`. Its
manifest is `.orbit/resources/scripts/<name>.yaml`, whose `entry` names the
program file in the workspace. A script step runs only while the script holds
an operator grant on the host running it. Granting runs nothing; the step runs
when a job reaches it.

A manifest with a missing or invalid entry is unavailable: jobs naming it
refuse with an error naming the manifest; other jobs still run. Repair it, or
delete a retired script's manifest and run `orbit script revoke <name>`. The
retired ux-rules routine left one: if set up, delete
`ux_rules_runner.yaml` under `.orbit/resources/scripts/` and run
`orbit script revoke ux_rules_runner`. `orbit doctor` reports it under
`retired-scripts`, and a manifest that fails to load under `script-grants`.

### Grants

A grant is the operator's host-local consent to run one script at one set of
content, bound to the digests of the manifest and the entry file. Editing
either makes the grant `stale`: the script does not run until an operator
grants it again at the new digests.

Only operators grant and revoke. An agent session can list, show and read
history but must not grant, even when it can edit the manifest or program.

```bash
orbit script grant <name>                          # grant at the current digests
orbit script grant <name> --read-root /srv/reports --write-root /srv/out
orbit script grant <name> --follower               # grant on a pull follower, not the owner
orbit script revoke <name>                         # revoke this host's grant
```

| Grant flag | Meaning |
|---|---|
| `--network` | `none`, `https` or `any`. Default: what the manifest requests. |
| `--read-root <path>` | Extra absolute read root. Repeatable. |
| `--write-root <path>` | Extra absolute write root. Repeatable. |
| `--env-pass <NAME>` | Extra environment variable name to pass. Repeatable. |
| `--follower` | Grant for a pull follower host instead of the workspace owner. |
| `--output-max-files <n>` | Most declared output files one step may keep, 1 to 64. Default 8. |
| `--output-max-file-bytes <b>` | Largest output file one step may keep, up to 64 MiB. Default 1 MiB. |
| `--memory-max <size>` | Memory ceiling of the script's scope (`MemoryMax=`): bytes with optional `K`, `M`, `G` or `T` suffix (powers of 1024), at least 1 byte; percentages and `infinity` refused. Default: `machine.worker_memory_max` (`50%` of RAM). |
| `--tasks-max <n>` | Process and thread ceiling of the script's scope (`TasksMax=`), at least 1. Default: `machine.worker_tasks_max` (`4096`). |
| `--cpu-quota <percent>` | CPU ceiling of the script's scope as a percentage of one core (`200` is two cores), at least 1. Default: `machine.worker_cpu_quota` (unset: no CPU limit). |

The three scope flags set the script's own Linux systemd scope
(`orbit-script-*`) and apply only on Linux; a macOS script step has no memory
or task limits. Each is capped at its host setting, so a grant can narrow but
never widen past the host. `--memory-max` narrows `MemoryMax=` only below
`machine.worker_memory_max`, and also `MemoryHigh=` when below
`machine.worker_memory_high`.

`--tasks-max` is capped at `machine.worker_tasks_max`. `--cpu-quota` is capped
at `machine.worker_cpu_quota` when set; when unset the grant's quota still
applies, so a grant can add a CPU limit the host lacks. systemd enforces
`--cpu-quota` only where it delegates the cpu controller. 0 is refused. Each
grant restates its scope ceilings, so a re-grant without the flags returns them
to host defaults.

Two host keys cap every script run, whatever its grant records:
`machine.script_timeout_max_seconds` (default `3600`) and
`machine.script_scratch_max_bytes` (default 1 GiB). They apply when the script
runs, on both platforms. A grant above a ceiling is not refused; the script runs
at the ceiling. To run a grant with a longer timeout, raise the key with
`orbit config set --global machine.script_timeout_max_seconds <seconds>`.

Every read and write root, from flags or the manifest's `requests`, must exist,
sit outside credential paths (`~/.ssh`, `~/.config/gh`, the keychains, …), and
pass a probe by the granting process: it lists the directory (or opens a file
root), and for a write root creates and removes a file. A failing root refuses
the grant, naming the path; nothing is granted.

Before every run, the process running the job repeats the probe; a missing or
denied root refuses the step with `script_root_unavailable`, naming the path,
and nothing runs. Orbit never creates a granted root.

A script declaring `files.outputs` keeps the regular files it writes at the top
level of `out/`; later steps read them as `steps.<id>.files` (`name`, `path`,
`bytes`, `media_type`, `sha256`). Manifest caps must fit the grant: asking for
more refuses the step with `grant_insufficient`, naming the flag to grant again
with. Each grant restates its output limits, so granting without the flags
returns to the defaults.

A step's whole set never exceeds 256 MiB. Output over the caps, a symlink, a
subdirectory or an unsafe file name fails the step and exposes none of its
files.

To file a task carrying those files, a later step of the same job runs the
shipped `attach_script_files` activity with `task_id` and `step` (the script
step's id), optionally `files` (names to attach; default all) and `path_prefix`
(prepended to each artifact path). Each file is attached as a task artifact from
bytes still matching the recorded SHA-256.

A changed file, a name outside the set, a file over the 1 MiB task-artifact
limit, or a script step that is not a direct, earlier step of the job refuses
the step and attaches nothing.

A manifest's `files.inputs` lists `{from, as}` entries. `from` may read the step
input (`{{ input.<field> }}`) and resolves, following symlinks, to a file or
directory inside the step's cwd tree or a granted read root (`--read-root`),
mounted read-only at `in/<as>` (`$ORBIT_SCRIPT_IN/<as>`).

An input that is missing, resolves elsewhere, or overlaps the workspace's
`.orbit/` or a credential path refuses the step before it runs with
`script_file_input_unavailable`, naming the input. Each attempt records every
input's name, source path and SHA-256 (for a directory, a digest over its tree)
as `input_files` in the `--json` output of `orbit run show` and `orbit script
history`.

A granted script step runs under `linux-bwrap-script-v1` on Linux and
`macos-sandbox-script-v1` on macOS; other platforms refuse with
`script_sandbox_unavailable`, as does a step started inside another sandbox (a
worker's own Seatbelt or Bubblewrap sandbox), which never runs nested.

The `RLIMIT_CPU` soft limit is the timeout rounded up to whole CPU seconds per
process, minimum 1; the hard limit is 10 CPU seconds later, capped at the
wrapper's inherited hard limit, and the script may raise its soft limit up to
it. `RLIMIT_NOFILE` is 1024 soft and hard, capped at the wrapper's inherited
hard limit, so the script cannot raise it. On Linux, network is off unless the
grant allows it.

`--network https` shares the host network but admits outbound TCP to port 443
only (it needs Landlock ABI 4; an older kernel refuses the step);
`--network any` shares it with no rule. Only variables named with `--env-pass`
(or the manifest's `requests.env_pass`) reach the script, copied from the
environment of the process running the job; `ORBIT_*` names and the profile's
own `PATH`, `HOME`, `TMPDIR`, `LANG` and `TZ` are never passed.

Passed values are redacted from the step's log, its output and
`orbit run show` / `orbit script history`. A manifest asking for more network
or another variable than its grant refuses with `grant_insufficient`. If the
sandbox itself fails, see [Linux sandbox](linux-sandbox.md).

On macOS a script step never has network: a grant with `--network https` or
`any` refuses the step with `script_sandbox_unavailable`.

The macOS profile allows the same paths as Linux, but the script sees its
scratch directory at its host path (use `$ORBIT_SCRIPT_IN`, `$ORBIT_SCRIPT_OUT`,
`$HOME` and `$TMPDIR`, never `/orbit-script`), and declared inputs are copied
into `in/`, counting against the scratch size limit.

There are no memory or task limits, a timed-out descendant calling `setsid` can
outlive the step (still confined), and file metadata outside the grant stays
visible; `orbit doctor` lists these gaps in its `script-sandbox` row.

With `machine.worker_containment = "strict"`, every macOS script step is
refused. macOS privacy permissions (TCC) apply on top of the profile and belong
to the process running the job (the Orbit clock's launch agent, or the `orbit`
binary it runs), not the terminal that granted. A root they deny refuses the
step with `script_root_unavailable`, naming the path and the System Settings >
Privacy & Security pane to allow it in.

### Grant states

`orbit script list` and `orbit script show` report one of:

| State | Meaning |
|---|---|
| `granted` | The grant's digests match the current manifest and entry file. |
| `stale` | A verified grant whose digests no longer match: a file changed after granting. |
| `ungranted` | A manifest with no grant. |
| `orphaned` | A grant whose manifest no longer exists. |
| `unavailable` | The manifest could not be loaded; its diagnostic names the error and remedy. |
| `witness_refused` | The stored grant is untrusted: its witness is missing or invalid, its row does not match the witness, or its timeout ceiling is outside `1..=4294967295` seconds. Review it and run `orbit script grant <name>` to re-authorize. |

### Grant requests

A script step refused with `grant_missing`, `grant_stale` or
`grant_insufficient` also raises a `script_grant` decision request, named in the
refusal. It carries the script, the digest it would grant, the refused grant's
digest, the diff against the last granted bytes, and requested against granted
capabilities.

An agent needing an ungranted or stale script raises a `script` act via
`orbit.decision` action `raise` instead of asking the operator to run `orbit
script grant <name>`: the card shows the same diff and offers "Grant and run".

A refusal at the same digest and capability set reuses the open request; after
an edit, the next refusal raises a new one superseding it. Requests live on a
`someday` task per script, titled ``Script grant requests: `<name>` ``, which
agents never pick up. A witness failure, missing sandbox or changed interpreter
raises none, since a grant would not clear it.

```bash
orbit decision list --gate script_grant     # open grant requests
orbit decision show <id>                     # script, digests, capabilities and the diff to review
orbit decision answer <id> grant             # write the grant at that digest (operator only)
orbit decision answer <id> reject            # leave the script ungranted
```

A `grant` answer writes the grant exactly as requested, with the answering
human as grantor; it is refused, writing nothing, if the script's bytes or
requested capabilities changed since the request. The same answer can come
from a registered [decision channel](plugins-decision-channels.md#decision-channels)
(provenance `decision-channel <name>`) or the dashboard. An agent session or
plugin callback can neither answer nor write a grant.

The dashboard's **Automation › Scripts** view lists every script with its state
(plus `revoked` for a grant withdrawn after it ran), digests, the commit that
made it stale, requested against granted capabilities, its open request and the
diff. An operator session can grant there; the action binds the digest shown, so
bytes changed after page load are refused.

A grant answer binds the catalog bytes in the workspace's primary checkout; a
step that ran from a worktree with different bytes is refused as superseded
until those bytes land.

### Verify a grant

```bash
orbit script list                  # NAME, ENTRY, GRANT, DIGEST for every script
orbit script show <name>           # manifest and entry paths, current and granted digests, network, grantor, detail
orbit script history <name>        # recent attempts, newest first, refusals included (--limit, default 20)
```

1. `orbit script list` shows `granted` in GRANT for each script you expect to
   run; `stale`, `ungranted` or `orphaned` means the step will not run.
2. `orbit script show <name>` reports `grant state: granted`, with current
   manifest and entry digests equal to the granted ones. A difference after an
   edit is staleness; grant again to accept the edited files.
3. After a run, `orbit script history <name>` lists each attempt, refused ones
   included.
