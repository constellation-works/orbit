---
type: context
summary: "Rules for filesystem writes, bounded child processes, and recorded owner and provider cancellation in Orbit code."
reader: "a contributor writing Rust code that touches files, spawns child processes or cancels runs"
question: "which helpers and rules govern filesystem writes, child processes and run cancellation?"
created_date: 2026-11-27
---

# Filesystem writes and child processes

Use `orbit_common::fs::io` for filesystem writes, `orbit_common::process` bounded runners for child processes, and identity-bound process handles for run cancellation. Production Clippy disallows raw `std::fs` writers and unbounded `Command` waits.

<a id="filesystem-writes"></a>

## Write files and directories safely

The production Clippy pass in `make ci-lint` disallows `std::fs::create_dir_all`, `std::fs::create_dir` and `std::fs::write`, including aliases. Use the `orbit_common::fs::io` helpers instead:

| Need | Helper |
|---|---|
| Orbit-owned directory | `create_private_dir_all`, or `create_private_dir` for exclusive creation |
| Replace a durable file | `atomic_write_text` or `atomic_write_bytes` |
| Replace a secret-bearing file | `atomic_write_private_text` or `atomic_write_private_bytes` (`*_no_follow` for secret stores) |
| Validate between staging and commit | `StagedTextFile` (dropping an uncommitted stage removes it) |
| Create a new private file exclusively | `write_new_private_text` |
| Deliberate new-file or disposable write (not atomic) | `write_text_with_parent` |

Each helper family adds specific guarantees:

- **Private directories:** `create_private_dir_all` and `create_private_dir` set owner-only permissions on Unix regardless of umask, leaving existing modes alone. If `create_private_dir` cannot set owner-only mode and `mkdir` did not already produce it, it removes the created directory and returns the error.
- **Durable replacements:** `atomic_write_text` and `atomic_write_bytes` stage a sibling, sync, rename and sync the parent, preserving permissions.
- **Private replacements:** `atomic_write_private_text` and `atomic_write_private_bytes` apply the same atomic sequence, setting mode `0600` on Unix even when replacing a broader-mode file; other platforms apply no private mode. Secret stores use `*_no_follow` (refusing a symlinked destination leaf at staging time) rather than hand-rolling stage and rename.
- **Exclusive private writes:** `write_new_private_text` stages and syncs a sibling, then hard-links it into place, failing if the path exists. The path never holds partial content. It sets mode `0600` on Unix and applies no private mode elsewhere.

### State permissions and Clippy exceptions

State and task-artifact writers must use the private helpers. Run `orbit doctor --fix-state-directory-permissions` to repair legacy writable state directories.

Scope any exception to the one intentional call and name its reason in `#[allow(clippy::disallowed_methods, reason = "...")]`. None promises crash-safe replacement. Test fixtures may write directly.

Current production filesystem exceptions cover:

- External source, installation, service-manager and user-selected task backup directories.
- Artifact exports to user-selected paths, including symlinks and devices.
- Scaffold source templates with their `--force` overwrite behavior.
- Test-gate marker files in scratch directories.

<a id="child-processes"></a>

## Spawn and supervise child processes

Production code never waits on a child without a deadline. Spawn children through the bounded runners in `orbit_common::process`:

| Runner | Behavior |
|---|---|
| `run_bounded` | Puts the child in its own process group, kills the group at the deadline and captures output |
| `run_bounded_capped` | Same as `run_bounded`, with capped output capture |
| `run_bounded_capped_typed` | Returns a failed spawn as `io::Error` for callers branching on its kind (such as `ETXTBSY` retry in `orbit update` and sandbox probes) |
| `run_bounded_capped_complete_typed` | Also requires stdout and stderr to reach EOF within the deadline (used by update version and admission-contract probes) |

In `run_bounded_capped_complete_typed`, a parent that exits while a descendant retains either pipe still times out. The runner tears down the group and closes both pipes. The other three modes tear down descendants and accept the direct child's status as soon as it exits.

All four runners delegate to `orbit_common::process::supervisor` with null stdin, keep-prefix sinks, a 200 ms termination grace and a 500 ms post-exit drain capped by the deadline. Signal interception and the stopped-descendant watch are disabled.

On Unix, capture runs on two stop-aware pipe workers joined within the drain budget, so no worker survives the probe. Output-worker setup, readiness and read failures return an execution error after group cleanup and worker joins, including in EOF completion mode. Prefix truncation and a bounded post-exit drain remain intentional outcomes.

Git failure diagnostics retain the child's exit code even when stderr is empty. When a supervised child exits without a code, the executor appends its actual termination status (including the signal number and name on Unix) to captured stderr. Timeout, cancellation and output-capture limits stay separate causes; an absent exit code alone does not identify a signal.

### Disallowed `Command` methods and exceptions

The production Clippy pass disallows `std::process::Command::output` and `Command::status`. An exception requires `#[allow(clippy::disallowed_methods, reason = "...")]`. Test fixtures may use both.

Current production exceptions have no natural deadline:

- The long-lived SSH stdio relay in `orbit-mcp`.
- Interactive or operator-watched `sudo` steps of `orbit init` on Linux.
- Streaming npm or browser installs and interactive `sudo` package installs in `orbit config browser-kit install`.

<a id="recorded-owner-and-provider-cancellation"></a>

## Cancel recorded owners and providers

Run cancellation captures identity-bound process handles before liveness and token verification. A replacement during verification therefore cannot be adopted even if its finite-resolution start time matches. Cancellation retains those handles across `SIGTERM`, both two-second grace intervals, and `SIGKILL`.

| Platform | Identity and signalling mechanism |
|---|---|
| Linux | `pidfd_open`, `pidfd_send_signal` and descriptor liveness |
| macOS | libproc unique process IDs and audit-token PID/version signalling |
| Other Unix or non-Unix | Fails closed without numeric PID signalling (non-Unix cancellation is unsupported) |

On macOS, cancellation refreshes an exec version only while the unique process ID still matches; a concurrent exec refuses the signal rather than treating the worker as gone. Missing kernel support and unreadable identity also fail closed without numeric PID signalling.

After the caller verifies the recorded token with the original handle retained, a live group leader authorizes a snapshot of its group members. Each member is bound to a separate identity before the leader is rechecked. Cancellation signals those retained identities individually, never a numeric PGID. Owners in shared groups are stopped individually.

Exit or group change during snapshot acquisition refuses group teardown; no later identity probe can suppress that refusal. If the retained leader exits during verification, a live or unreadable numeric group also refuses teardown rather than authorizing a replacement snapshot.

Members created after the snapshot, a reused PGID, or unavailable group liveness can leave cancellation incomplete. Group probes are evidence for refusal only and never authorize additional signals. Claims and reservations stay held until teardown is confirmed, protecting unrelated processes over forcibly clearing an uncertain group.
