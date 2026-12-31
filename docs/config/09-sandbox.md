---
type: context
summary: "What the worker sandboxes allow: shared Cargo and compiler caches on Linux and macOS, and pseudo-ttys on macOS."
reader: "an operator tuning what agent workers may touch inside their OS sandbox"
question: "what can an agent worker touch inside its OS sandbox?"
created_date: 2026-11-27
---

# Sandbox configuration

Worker sandboxes share one Cargo cache on both operating systems and allow `pseudo-tty` devices on macOS, while keeping Cargo credentials denied. A worker is the process Orbit starts to run an agent. Its sandbox is `sandbox-exec` on macOS and Bubblewrap on Linux.

For the weekly host-health auto-task, see [Host-health configuration](29-host-health.md). [Where the other questions went](#where-the-other-questions-went) keeps the old section links working.

**On this page**

- [Share Cargo caches between workers](#share-cargo-caches-between-workers)
- [Share the host cache between workers](#share-the-host-cache-between-workers)
- [Default environment file denials](#default-environment-file-denials)
- [Use pseudo-ttys on macOS](#use-pseudo-ttys-on-macos)
- [Where the other questions went](#where-the-other-questions-went)

## Share Cargo caches between workers

Both OS sandboxes let workers share one Cargo cache. Inside a worker:

| Path | Access |
|---|---|
| `$CARGO_HOME/registry`, `$CARGO_HOME/git` | Read-write |
| `$CARGO_HOME/.package-cache`, `.package-cache-mutate` | Read-write. These are cargo's download locks, so concurrent workers stay serialized |
| `$CARGO_HOME/bin` | Read and execute, never write |
| `$CARGO_HOME/credentials.toml`, `$CARGO_HOME/credentials` | Read-denied |
| `$CARGO_HOME`, `$CARGO_HOME/.global-cache` | Read-only |

`$CARGO_HOME` is the child's variable if you pass it through [`[execution.env].pass`](10-execution.md#executionenv--the-agent-subprocess-environment). Otherwise it is `~/.cargo`.

A sandbox profile is the set of paths a worker may read and write. The cache grant applies only to profiles that already grant some write, such as `implementer`, `unrestricted` and `docs_writer`. Read-only profiles get none:

- `reviewer` reads the [workspace](README.md#where-config-lives) but writes nothing.
- `pure_compute` neither reads nor writes the workspace.

On Linux, a cache path missing on the host is skipped, not created.

## Share the host cache between workers

Workers whose profile grants some write also share `~/.orbit/cache`, on both operating systems. Compiler caches use it. Inside such a worker:

| Path | Access |
|---|---|
| `~/.orbit/cache` | Read-write |
| `~/.orbit/cache/bin` | Read and execute, never write |
| The rest of `~/.orbit` | Read-only or hidden |

Treat everything a worker may write as the worker's:

- Keep no program there that a build outside the sandbox starts. Install tools into `$CARGO_HOME/bin` or another place workers cannot write.
- Do not let a build outside the sandbox reuse compiled output from there.

Orbit creates `~/.orbit/cache/bin` before the worker starts. If `bin` is a link or a file, the worker gets no write access to `~/.orbit/cache` at all, and Orbit logs a warning.

## Default environment file denials

The shipped policy denies reads and writes to paths named `**/.env`, `**/.env.*`, `**/*.env` and `**/*.env.*`. On macOS these names are compared case-insensitively. On Linux, Orbit enforces the glob denials for policy-aware access and worker writes. Bubblewrap does not enforce general read globs for child processes.

The shipped `**/*.env.*` rule skips these exact rustdoc basenames wherever the selected profile already permits the operation:

`attr.Env.html`, `derive.Env.html`, `enum.Env.html`, `enum.Env.js`, `fn.Env.html`, `macro.Env.html`, `macro.env.html`, `struct.Env.html`, `struct.Env.js`, `trait.Env.html`, `trait.Env.js`, `type.Env.html`, `union.Env.html` and `union.Env.js`.

On macOS, these fourteen names match without regard to case. A file named `struct.Env.html.bak` is still covered. A workspace-authored deny can also cover a listed basename.

To opt out of this exception on a host, set `metadata.annotations."orbit.stock-dotenv-sidecars"` to `"0"` in `~/.orbit/resources/policies/default.yaml`. Deleting the annotation does not opt out, because the file then matches an older Orbit's default and startup migration restores the exception on the next run; set it to `"0"` instead. Startup migration turns on the exception only when the on-disk default policy matches byte-for-byte what an older Orbit wrote, so files with `"0"`, comments, labels or custom rules never have the exception switched on. When an init or startup merge rewrites the file to add a missing shipped rule, labels and annotations (including `"0"`) are preserved, and a non-stock file without `orbit.stock-dotenv-sidecars` receives `"0"` so a later run never turns the exception on; YAML comments do not survive the rewrite. Deleting a shipped rule or `!` exception does not last; to keep a path denied, add an operator deny rule (for example at the end of `denyModify`).

## Use pseudo-ttys on macOS

The macOS profile allows `pseudo-tty`. It also allows read, write and ioctl on `/dev/ptmx`, and read, write and ioctl on `/dev/ttys[0-9]+`.

So `openpty` and `posix_openpt` work inside a worker. A test that drives a CLI through a real terminal is one use. Other PTYs remain subject to normal OS checks. Linux needs no equivalent rule.

## Where the other questions went

These questions have their own pages. Each old section of this page links to its new home, and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="turn-host-health-on-off-or-on-another-schedule"></a>[Turn host-health on, off or on another schedule](29-host-health.md#turn-host-health-on-off-or-on-another-schedule) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
| <a id="what-a-host-health-pass-collects"></a><a id="when-a-finding-qualifies"></a><a id="how-the-owner-files-tasks"></a><a id="what-else-a-pass-records"></a>[What a host-health pass collects](29-host-health.md#what-a-host-health-pass-collects) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
| <a id="where-host-health-reads-service-names"></a>[Where host-health reads service names](29-host-health.md#where-host-health-reads-service-names) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
| <a id="check-hosts-other-than-the-owner"></a>[Check hosts other than the owner](29-host-health.md#check-hosts-other-than-the-owner) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
| <a id="where-findings-go"></a><a id="what-every-filing-contains"></a>[Where findings go](29-host-health.md#where-findings-go) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
| <a id="what-a-pass-attaches"></a><a id="limits-and-resuming"></a><a id="what-the-artifacts-may-contain"></a>[What a pass attaches](29-host-health.md#what-a-pass-attaches) | [How do I run and tune the weekly host-health check?](29-host-health.md) |
