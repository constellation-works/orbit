---
title: Job scripts
description: "Manifest format, host grants, sandboxing, and file input and output rules for workspace script steps."
reader: "an operator running a workspace script from a job step"
question: "how do I run my own script from a job?"
---

Write a `kind: Script` manifest under `.orbit/resources/scripts/<name>.yaml`, grant it on the host with `orbit script grant <name>`, and call it from a [job step](/reference/job-yaml/#step-bodies) as `target: script:<name>`.

Orbit runs the script from your workspace under a host sandbox. A [routine](/concepts/scheduling/#routine) cannot target a script directly; wrap it in a one-step job.

## Script manifest

A script manifest declares a program file in the workspace and the capabilities it asks for:

```yaml
schemaVersion: 1
kind: Script
metadata:
  name: package
spec:
  description: Package the built site into a tarball and report its digest.
  entry: tools/package.sh
  interpreter: [bash]
  args: ["--out", "out/", "--label={{ input.label }}"]
  requests:
    network: none
    timeout_seconds: 300
```

| Field | Default | Meaning |
|---|---|---|
| `entry` | Required | Workspace-relative program file. After symlinks, must be a regular file inside the workspace, outside `.git/` and `.orbit/state/`. |
| `description` | Empty | What the script does. |
| `interpreter` | Entry's `#!` line | One direct interpreter, such as `[bash]` or `[python3]`. Orbit refuses launchers and interpreter arguments, including inline code. |
| `args` | None | One argv element each. `{{ … }}` templates render against the step input and are never split or globbed. |
| `input_schema_json`, `output_schema_json` | None | JSON Schema for the step input and the script's JSON output. |
| `files.inputs` | None | Read-only inputs. See [Input files](#input-files). |
| `files.outputs` | None | Output file caps. See [Output files](#output-files). |
| `requests.network` | `none` | `none`, `https`, or `any`. |
| `requests.read_roots`, `requests.write_roots` | None | Extra paths the script asks to read or write. |
| `requests.env_pass` | None | Host environment variable names the script asks for. `ORBIT_*` names are never passed. |
| `requests.timeout_seconds` | None | Requested time limit, at least 1. |

Unknown fields are refused, so the manifest cannot hold inline code. Entries under `requests` are asks; the operator grant decides what the script gets.

## Grant a script

A script runs only under an operator grant bound to the digests of the manifest and the entry file. Editing either file makes the grant stale. Use a system interpreter. Orbit accepts sh, bash, dash, zsh, ksh, fish, node, nodejs, Python, Perl, Ruby, Lua and PHP. The last five may include a numeric version. A shebang such as `#!/usr/bin/env python3` is resolved to Python at grant time. Replace launcher lists with the direct interpreter. For a shebang such as `#!/bin/bash -eu`, move `set -eu` into the script. Grant the script again after editing. At grant and execution time, Orbit requires root ownership of the resolved interpreter and every parent directory, with no group or other write permission. Inside Orbit’s single-user Linux sandbox, the private root must be read-only and owned by the mapped worker. The resolved interpreter must be in a system binary directory under `/bin`, `/sbin`, `/usr/bin` or `/usr/sbin`. Every host component in that path must be read-only and have an unmapped owner. Replace user-managed interpreters and grant again. Agent sessions cannot grant or revoke scripts.

```bash
orbit script grant package
orbit script list
orbit script show package
orbit script history package
orbit script revoke package
```

`orbit script grant` accepts `--network`, `--read-root`, `--write-root`, `--env-pass`, `--follower`, `--output-max-files`, `--output-max-file-bytes`, `--memory-max`, `--tasks-max`, and `--cpu-quota`.

The last three flags set the script's own systemd scope on Linux. Each defaults to this host's `machine.worker_*` value and is capped at it.

`orbit script list` and `orbit script show` report each script as `granted`, `stale`, `ungranted`, `orphaned`, `witness_refused`, or `unavailable`. `orbit script history` lists every attempt, refusals included.

## How a script runs

Orbit checks the grant before spawning anything. These refusals fail the step without retry:

| Code | Cause |
|---|---|
| `grant_missing` | No grant, or an expired one. |
| `grant_stale` | The manifest or entry changed since the grant. |
| `grant_insufficient` | The manifest requests more than the grant allows. |
| `script_sandbox_unavailable` | The host cannot apply the sandbox, or Orbit itself runs inside one. |
| `script_follower_refused` | A pull follower without a `--follower` grant. |

### Filesystem and environment

The script sees its interpreter, its working directory (a run worktree read-write, or the workspace root read-only), its granted roots, and a scratch directory. It never sees `.orbit/`, the global Orbit root, or credential paths under `HOME`.

Its environment holds only fixed `PATH`, `HOME`, `TMPDIR`, `LANG`, and `TZ`, the `ORBIT_SCRIPT_*` step context, and each granted `env_pass` variable. Passed values are redacted from the log, the step output, and the recorded argv, but not from output files.

### Platform sandbox rules

| | Linux | macOS |
|---|---|---|
| Sandbox | Bubblewrap | Seatbelt |
| `network: none` | Own network namespace. The host's `127.0.0.1` is unreachable. | Supported. |
| `network: https` | Outbound TCP to port 443 only. Needs Landlock ABI 4. | Refused with `script_sandbox_unavailable`. |
| `network: any` | Shares the host network. | Refused with `script_sandbox_unavailable`. |
| Scratch directory | `/orbit-script` | A host path. Read it from `ORBIT_SCRIPT_IN` and `ORBIT_SCRIPT_OUT`. |

On macOS, `machine.worker_containment = "strict"` refuses every script step. Privacy permissions (TCC) apply to the process that runs the job.

### Host ceilings

A script's timeout and scratch directory are capped at the host's `machine.script_timeout_max_seconds` (default 3600 seconds) and `machine.script_scratch_max_bytes` (default 1 GiB), even when the grant records more. See [Configuration](/reference/config/#this-machine).

### Stdin, stdout, and exit status

Orbit writes the step's rendered input to stdin.

| Result | Outcome |
|---|---|
| Exit 0, stdout is one JSON doc (≤ 1 MiB) matching `output_schema_json` | Stdout becomes the step's output. Empty stdout with no schema gives `{}`. |
| Exit 0 with any other stdout | The step fails without retry: `script_output_invalid`. |
| Nonzero exit, signal, or timeout (`script_timeout`) | Failed attempt with `{exit_code, signal, timed_out}` as output, retried per the step's `retry`. |

## Input files

Declare read-only input files or directories under `files.inputs`:

```yaml
spec:
  files:
    inputs:
      - from: "{{ input.brief }}"
        as: brief.md
      - from: site/dist
        as: site
```

| Field | Meaning |
|---|---|
| `from` | Path rendered against step input. Relative paths resolve against cwd. Must be inside that tree or a `--read-root`. |
| `as` | Plain file name, unique in the manifest, with no `/`. The script reads it at `$ORBIT_SCRIPT_IN/<as>`. |

An input that is missing, resolves elsewhere, overlaps `.orbit/` or a credential path, or holds more than 100,000 entries refuses the step with `script_file_input_unavailable`.

## Output files

A manifest returns files by declaring caps under `files.outputs`. Write output files directly inside `$ORBIT_SCRIPT_OUT`. Subdirectories are not kept.

```yaml
spec:
  files:
    outputs:
      max_files: 4
      max_file_bytes: 262144
```

| Field | Range | Grant default |
|---|---|---|
| `max_files` | 1 to 64 | 8 |
| `max_file_bytes` | 1 to 67108864 (64 MiB) | 1048576 (1 MiB) |

Setting either cap declares outputs, and an omitted cap takes the grant's value. A manifest with no caps keeps no files. To allow more than the defaults, pass the flags when granting:

```bash
orbit script grant package --output-max-files 4 --output-max-file-bytes 262144
```

A re-grant without those flags returns to the defaults. A set's total size is at most `max_files` times `max_file_bytes`, and never more than 256 MiB.

Orbit keeps files only when the attempt exits 0 and its stdout is valid. It checks the whole output directory, and one failure keeps no files:

| Code | Cause |
|---|---|
| `script_outputs_invalid` | Not a regular file, name starts with `.`, or name is not 1–128 bytes of ASCII letters, digits, `.`, `_`, and `-`. |
| `script_outputs_over_cap` | Too many files, a file over `max_file_bytes`, or a total over the cap. |
| `script_outputs_unavailable` | The set could not be stored. |

A later step reads the kept set as `steps.<id>.files`, a list of entries with `name`, `bytes`, `media_type`, and `sha256`.

### Attach output files to a task

The shipped `attach_script_files` activity attaches a script step's kept files to a task as [task artifacts](/concepts/tasks/#task-artifacts).

```yaml
steps:
  - id: render
    target: script:render_report
  - id: attach
    target: activity:attach_script_files
    default_input:
      task_id: "{{ input.task_id }}"
      step: render
      files: ["report.pdf", "summary.json"]
      path_prefix: "report-outputs/"
```

| Input | Meaning |
|---|---|
| `task_id` | Required. The task that receives the artifacts. |
| `step` | Required. Direct, earlier, successful script step of the same job. |
| `files` | File names to attach. Default: every file in the set. |
| `path_prefix` | Text placed before each file name to form the artifact path. Include the trailing `/`. |

The activity attaches all selected files or none. It refuses any file over the 1 MiB task artifact limit, any path with `..` segments, and reserved paths: `mutation-proposals/`, `mutation-receipts/`, and names starting with `review-` (except a valid `review-report.json`). A re-run replaces the artifacts at the same paths.
