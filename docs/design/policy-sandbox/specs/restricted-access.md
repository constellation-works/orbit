---
type: design
title: "Spec: restricted reads and restricted network for agent workers"
summary: "Proposal: per-workspace allowlists for what a sandboxed agent worker may read and which hosts it may reach, seeded from observed runs and managed in the dashboard"
owner: claude
status: Draft
feature: policy-sandbox
doc_role: spec
tags: [policy-sandbox, sandbox, network]
paths: ["crates/orbit-exec/src/linux_sandbox/**", "crates/orbit-exec/src/linux_landlock/**", "crates/orbit-exec/src/macos_sandbox/**", "crates/orbit-engine/src/sandbox_spawn.rs", "crates/orbit-web/**"]
related_features: [user-interface, auditability, auto-concurrency]
created_date: 2026-12-14
updated_date: 2026-12-14
---

# Spec: restricted reads and restricted network for agent workers

This is a proposal. None of it is built, and [2_design.md](../2_design.md) still describes what ships.
It answers the read-policy and network-policy halves of the first open question in
[3_vision.md](../3_vision.md#1-open-questions).

With `restricted_reads` enforced, an agent worker can read only listed paths. With
`restricted_network` enforced, it can reach only listed hosts. Each workspace has its own lists on each
host. Orbit records what runs touch and suggests entries; an operator decides what goes on the list.

## Why This Exists

The worker sandbox confines writes to named roots. Reads and network work the other way round:

| Access | Today | Enforced by this proposal |
|---|---|---|
| Write | Only named roots | Unchanged |
| Read | Everything, minus a fixed list of credential and state paths | Only named roots, minus the same fixed list |
| Network | Everything | Only named hosts |

A deny list has to name every sensitive location in advance. A new browser, a relocated config
directory or a private repository next door is readable until somebody adds it. An allowlist fails the
other way: what nobody thought about is closed.

The cost of an allowlist is knowing what to put on it. Toolchains, caches and provider CLIs read from
many places, and the set differs by workspace and host. Recording real runs makes the list practical to
write.

## 1. Modes

Two independent settings, each with the values `machine.auto_concurrency.mode` already uses:

| Mode | Worker behaviour | Recorded |
|---|---|---|
| `off` | As today | Nothing |
| `shadow` | Not restricted by the lists | What the run touched, and what `enforce` would have blocked |
| `enforce` | Anything not listed is refused | The same, plus each refusal |

- The settings are `restricted_reads` and `restricted_network`. They are saved per workspace, per host,
  in the access file (§2).
- They apply to every sandboxed CLI agent step that host launches for the workspace.
- `orbit run auto --restricted-reads <MODE>` and `--restricted-network <MODE>` set the mode for one
  drain. A flag can tighten the saved mode (`off` → `shadow` → `enforce`) and never loosen it.
- A drain pulling from another host uses the executing host's lists, because paths are local to it. Its
  mode is the stricter of the owner's request and the executing host's setting.
- `off` is the default until the trial in §8 has measured what `shadow` costs. If that is small,
  `shadow` becomes the default for normal runs.

`enforce` never degrades. If the host cannot enforce a requested restriction, or the access file exists
and cannot be read, the launch is refused before the agent starts, with the reason. This follows
[Sandbox availability is a host precondition](../4_decisions.md#sandbox-availability-is-a-host-precondition-not-a-runtime-fallback).
`allow_fallback` does not apply to a run that requested `enforce`.

## 2. The lists

What a worker may reach is computed at each launch:

```text
allowed = Orbit's base  +  this run's own roots  +  the workspace list
refused = the fixed denies, always, whatever is allowed above
```

| Part | Reads | Network | Who changes it |
|---|---|---|---|
| Base | System directories, trust stores, `PATH` directories, the selected provider's own state directory, the Orbit runtime files a worker needs | The selected provider's API and login hosts | An Orbit release |
| Run roots | The worktree, its git common directory, the run's scratch directory, every path the profile may write | None | Computed |
| Workspace list | Operator entries, e.g. `~/.cargo/registry`, `~/.rustup` | Operator entries, e.g. `github.com`, `*.crates.io` | An operator |
| Fixed denies | The credential and state paths masked today, and the policy's `denyRead` rules where the backend can express them | Loopback, link-local and private addresses, unless an entry names that address | An Orbit release or the policy file |

The activity's own `read` profile still applies, so `pure_compute` gains nothing from the workspace
list.

**Entry shape.** A read entry is an absolute path or a `~/` path, and covers the tree below it. A network
entry is an exact host or `*.` plus a domain, with a port that defaults to 443. `/`, the home directory
itself, `*` and a bare top-level domain are refused as entries: each one turns the list off without
saying so.

**Where they live.** `~/.orbit/access/<workspace_id>.toml`, owner-only, written by the operator commands
and the dashboard:

```toml
restricted_reads = "enforce"
restricted_network = "shadow"

[[read]]
path = "~/.cargo/registry"
note = "crate sources"
added_by = "operator"
added_at = "2026-12-14T18:00:00Z"

[[network]]
host = "*.crates.io"
port = 443
```

It is deliberately not in either of the obvious places:

- **Not the workspace's `.orbit/config.toml`.** That file is versioned and workers may edit it, so a
  worker could propose its own access.
- **Not `orbit.db`.** Nested Orbit tools write there from inside the sandbox. Script grants keep their
  authoritative half outside it for the same reason.

No worker profile grants writes to `~/.orbit/access/`.

## 3. Observed access is evidence, never permission

Orbit never adds an entry on its own, in any mode. A recording shows what an agent did, not what it
should be able to do: if one run reads something it had no business reading, an automatic list would
permit that from then on.

- An observation becomes a **suggestion**. Only an operator turns it into an entry.
- A path under a fixed deny is never suggested. If it was attempted, it shows as a refusal.
- Observations are treated as untrusted text wherever they are shown.

**Folding.** Suggestions name roots, not files. An observed path folds to the first of these that
contains it: a known tool root (Cargo, rustup, npm, a provider's directory), the enclosing git
repository, or the directory two levels below home. A path outside home folds to its top two levels. A
suggestion can always be narrowed before it is allowed.

**What is stored.** One row per workspace, host, kind and folded root or host name: first and last seen,
number of runs, the crews that touched it, the latest run ID and whether it was refused. File names
below the root, URLs and request contents are not kept.

| Reader | Reads it for | Size |
|---|---|---|
| Operator, in the dashboard or CLI | Deciding what to allow and what to remove | Capped at 500 rows per workspace, host and kind. Repeat runs update rows. At the cap the oldest unlisted row is dropped and the page says so |
| Operator, on a failed run | Seeing whether a refusal caused the failure | At most 20 refusals in the run's detail, then a count |

## 4. Enforcing reads

**Linux.** Add a Landlock ruleset inside the existing Bubblewrap wrapper. Bubblewrap keeps doing writes
and the masks; Landlock grants read and execute on the allowed roots only. Orbit already compiles read
roots this way for plugin backends (`LandlockBoundary`), and its minimum kernel ABI stays as it is.

**macOS.** Replace the profile's `(allow file-read*)` with allow rules for the listed roots, plus
`file-read-metadata` where path lookup needs it. The existing denies stay after them.

Both platforms then behave alike: a refused read is a permission error rather than a missing file, so
agents and tools report something a person can act on. File metadata such as names and sizes may stay
visible outside the list. The promise covers contents.

**Alternative considered.** Build the Linux view from bind mounts of only the allowed roots, as granted
scripts do. It hides names as well, but an unlisted path then looks absent, which sends an agent hunting
for or reinstalling a tool that is there.

## 5. Enforcing network

A per-run proxy on the host decides by host name, and the sandbox leaves no other way out.

1. Orbit starts the proxy beside the run's plugin broker, and it ends with the run.
2. The worker gets `HTTPS_PROXY` and `HTTP_PROXY` pointing at it.
3. **Linux:** the worker loses the host network namespace. A small relay on its private loopback forwards
   to the proxy over a Unix socket mounted into the sandbox.
   **macOS:** the profile allows outbound connections only to the proxy's loopback port.
4. The proxy matches the requested host and port against the list, resolves the name itself, refuses an
   address covered by the fixed denies, and connects.

The proxy does not decrypt anything. It sees the host and port of an HTTPS connection, not the path or
contents, so `github.com` cannot be narrowed to one repository.

A client that ignores the proxy settings has no network under `enforce`. SSH remotes also stop working;
workers already cannot read `~/.ssh`.

In `shadow` the proxy allows everything and records it, and the host network stays available. Direct
connections that bypass the proxy are recorded where the observer in §6 can see them.

**Alternative considered.** Filter by IP address or port in the kernel. Landlock can limit TCP by port
but not by host, and provider and registry addresses change, so such a list would either break often or
allow whole cloud ranges.

## 6. Observing

Network observation comes from the proxy. Reads need an observer that works without root and is cheap
enough to leave on:

| Platform | Candidate | Unknown |
|---|---|---|
| Linux | A seccomp user-notification filter on file opens and `connect` | Whether it works at all here, and its overhead on a build-heavy run |
| macOS | The sandbox profile's `(with report)` modifier, read from the system log | Overhead and dropped events on a build-heavy run, and how to tie events to one run |

Bubblewrap cannot supply this itself. It sets up the mounts and starts the worker; the kernel then serves
each read, and Bubblewrap keeps no record of them. On macOS the kernel checks every read against the
profile and can log the result.

A small check on 2026-12-14 confirmed the macOS route. With `(allow file-read* (with report) …)` on one
directory, `log show` returned all 200 files a short burst read, and a separate denied read, without root.
The account was in the `admin` group; one that is not may be unable to read the log. The Linux candidate
has not been tried. If either fails the trial, that platform records reads only in sampled
runs, with a slower tracer. Enforcement does not depend on the observer. Without one, a refused read
still reaches the agent as an error, but Orbit cannot list it.

## 7. Managing the lists

**Dashboard.** A new page, **Settings › Access** (`#config/access`), for the selected workspace and host,
with a Reads and a Network tab. Each tab has the mode control and three groups:

| Group | Shows | Actions |
|---|---|---|
| Suggested | Root or host, runs that touched it, crews, last seen, link to the latest run. Refusals first | Allow, Edit then allow, Ignore |
| Allowed | Entry, note, who added it and when, last used | Edit, Remove |
| Always on | Orbit's base entries and fixed denies, collapsed | None |

- Beside the mode control: how many runs in the last seven days `enforce` would have blocked. That is
  the number to look at before switching.
- An allowed entry that no run has used for 30 days is marked unused, so lists can shrink.
- Run detail lists that run's refusals, each linking to the page. A run that fails after a refusal names
  it in its failure summary. Orbit does not retry the run or widen the list.
- The drain start form gains the two mode selects.

**CLI.** `orbit access list`, `allow`, `remove`, `ignore` and `mode` do the same work.

**Authority.** Changing a list or a saved mode is an operator-only operation on every surface, and each
change is audited. Workers and MCP sessions can neither change the lists nor request a change. An edit
carries the revision it was based on, so two people cannot overwrite each other unnoticed. Changes apply
to the next launch, never to a running worker.

**Run record.** The sandbox audit metadata already carries `read_enforcement`. It gains the value
`read_allowlisted`, a matching `network_enforcement` field, and a digest of the effective lists.

## 8. Delivery

Each step stands alone, and a later step starts only when the one before it holds.

1. **Trial, nothing shipped.** Record ten real runs in one workspace on each platform, across at least
   two providers. Measure the distinct folded roots and hosts, what the last three runs add to the list
   from the first seven, and the added wall time.
2. **Lists, network `shadow`, the dashboard page.** Network goes first because its observer is the proxy.
3. **Network `enforce`.**
4. **Reads `shadow`**, with the observer the trial chose.
5. **Reads `enforce`.**

**What the trial must show.** The design holds if, beyond Orbit's base, a workspace needs at most 40
entries per kind, the last three runs add at most two, and recording adds at most 5% to wall time. If
lists run to hundreds or keep growing, hand-managed lists are the wrong tool and this proposal goes back
to design. These bounds are proposed, not measured.

**Acceptance for `enforce`**, run inside the real sandbox on both platforms:

- A listed path reads and an unlisted one is refused. A fixed deny beneath a listed path stays refused.
- A listed host connects. An unlisted host, a direct connection that ignores the proxy, and a listed name
  that resolves to a private address are all refused.
- A host that cannot enforce refuses the launch.
- Each shipped provider completes a task with the base entries plus the workspace list.

## 9. Limits

1. **An allowed host can receive anything the worker can read.** A worker that can push to `github.com`
   can send data there. The two lists work best together: the read list limits what there is to send.
2. **This is not full isolation.** Process, IPC and Orbit's own runtime store grants are unchanged and
   belong to other parts of this feature. The settings are named for what they do for that reason.
3. **Host-side helpers sit outside the lists.** Plugin backends, GitHub reads through the broker, and
   delivery run on the host under their own rules.
4. **Lists are per host.** A workspace that runs on three hosts has three lists to keep.
5. **Wildcards in `denyRead` stay limited on Linux**, as [2_design.md §10](../2_design.md#10-concerns--honest-limitations)
   records.

## 10. Open questions

| Question | Recommendation |
|---|---|
| Should entries be shareable between hosts? | Not at first. Add a copy action if keeping several lists proves tedious |
| On macOS the proxy port is the only loopback a worker can reach, so tests that start a local server would fail. Linux workers have a private loopback and are unaffected. Should macOS allow more? | Let an operator list `localhost` with a port. Opening all of loopback would expose every local service on the host |
| Should a list differ by crew or activity? | No. One list per workspace until a real case needs more |

## Task References

None yet. The trial gets the first task once the design is approved.
