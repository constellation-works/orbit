---
type: design
status: Accepted
summary: "Spec: Press binding — a write to an operator dashboard needs a token that an enrolled browser holds; an accident guard against a sandboxed run pressing as the operator"
last_validated: 2026-12-10
tags: [operator-act, remote-access, security]
created_date: 2026-12-09
---

# Spec: Press Binding

The operator approved this spec on 2026-12-10 ([ORB-34922]), without the approval seal listed
under [alternatives rejected](#alternatives-rejected). All three [build stages](#build-stages)
are built ([ORB-34960], [ORB-34962], [ORB-34964]): a server started with `--operator` refuses an
unsafe request that carries no press token and did not arrive on the forward socket. It settles
the prerequisite named in
[the acts design §11](../2_design.md#11-concerns--honest-limitations), which holds stage 4
(`free_form`) until a dashboard press is bound to the operator.

A write to a dashboard started with `--operator` is accepted only from a browser the operator
enrolled, or from another host's dashboard over the private forward socket. The server enrols the browser it opens. Other browsers need a ticket.
Enrolment lasts eight hours and covers every write in that period.

## Why This Exists

The operator session is one flag set at server start (`set_operator_session`,
`crates/orbit-web/src/serve.rs`; `operator`, `crates/orbit-web/src/state/dashboard/state.rs`).
Every request the server admits then holds operator capability. The origin guard admits any
local process: its own comment says a loopback Host is not authentication, and that a local
process can forge the Tailscale identity header (`require_localhost_origin`,
`crates/orbit-web/src/api/origin.rs`).

The caller that matters is a sandboxed run on the same host.

| Fact | Anchor |
|---|---|
| A Linux worker's sandbox shares the host's network, so it reaches the loopback port | `--share-net` in `base_namespace_args`, `crates/orbit-exec/src/linux_sandbox/root.rs` |
| A macOS worker's profile allows the network | `(allow network*)`, `crates/orbit-exec/tests/sandbox_profile_goldens/macos/leaf_worker.sbpl` |
| A Linux worker can read the host's config, which names the trusted host and login to forge | Read-only host mounts in `append_host_entries`, `crates/orbit-exec/src/linux_sandbox/root.rs` |
| On both platforms a worker may also write the task records, the host store and the provider homes | `crates/orbit-core/tests/sandbox_profile_goldens/linux/leaf_worker.txt`; the macOS golden above |

Today such a run can answer triage and change settings as the operator. With `free_form` it
could approve a command line that then runs outside its own sandbox, in one request. This
spec closes that path: an over-eager run pressing through the dashboard. It is an accident
guard. It does not contain a run that sets out to escape, because the last row above gives
such a run other ways out ([below](#what-it-stops-and-what-it-leaves-open)).

An earlier build had this mechanism: a browser-session credential that confined agents could
not read ([ORB-18488]), added ahead of a dashboard terminal and removed in a configuration
reduction ([ORB-22808]). The record of that choice, "no per-launch request credential"
([operations-as-data decisions](../../operations-as-data/4_decisions.md#the-dashboard-takes-operator-authority-from-its-session-only)),
was made when a forged press reached nothing outside the sandbox ([ORB-23047]). This spec
replaces that point. Every sandbox still hides the directory that build used (`WEB_SESSION_DIRECTORY`,
`crates/orbit-exec/src/credential_paths.rs`).

## How the operator reaches a dashboard today

Read from the two running hosts on 2026-12-10.

| Path | What it is |
|---|---|
| Laptop | `orbit web serve --operator --global` started in a terminal, a browser on `127.0.0.1` |
| Server host | A long-running `orbit web serve --no-open --operator`, with `machine.web.trusted_hosts` and `trusted_logins` set, so a phone or laptop browser reaches it by its Tailscale Serve name ([ORB-28627]) |
| Another host through this one | `/api/on/<host>/...`. A write travels over SSH to the remote's owner-only Unix socket (`send_forwarded`, `crates/orbit-web/src/api/forward.rs`; `OwnerListener`, `crates/orbit-web/src/forward_socket.rs`) |
| `orbit web connect` | A browser here, through an SSH local forward, on the remote's own server |
| Desktop app | Its own `orbit web serve`, shown in the app's window (`desktop/src/sidecar.rs`) |

## The rule

On a server started with `--operator`, a request with an unsafe method is refused unless it
carries a valid press token or arrived on the forward socket. One gate, beside the origin
guard, in front of every route. Two routes are outside it: the ticket exchange below, and the
lease intake socket, which is its own listener.

A refused request gets a typed 403 that names the remedy, `orbit web open`. Reads are
unchanged. A server without `--operator` is unchanged.

| Term | Meaning |
|---|---|
| **Press key** | 32 random bytes for each host, in `~/.orbit/run/press.key`, mode 0600 in a 0700 directory, written the first time a server starts with `--operator`. It survives restarts and updates |
| **Press token** | The browser holds an issue time and a random id authenticated together under the press key. The server checks the signature and age without storing a session |
| **Ticket** | A code good for one exchange within five minutes, carried in a URL fragment. The page trades it at `POST /api/session` for a token and removes it from the address bar |

The browser keeps the token in `localStorage` and sends it in a request header. It is not a
cookie: a browser sends a loopback cookie to every port on that host name, so a dev server a
run started would receive it when the operator opened that page. Storage is separated by
port. A plugin page cannot read it, because its frame has an opaque origin
(`crates/orbit-web/assets/dashboard/js/plugin-page.js`).

A token expires eight hours after the ticket exchange. Writes and server restarts
leave that deadline unchanged. Earlier tokens without a signed issue time are refused.
Enrol again with `orbit web open` or a new ticket. `orbit web open --reset` replaces
the press key and ends every token on that host immediately.

## Enrolling a browser

| Path | What happens | Added step |
|---|---|---|
| Laptop, the server opens the browser | It opens a ticket URL. The launcher is given a private file that redirects to it, so the ticket is not in a process's arguments. A tab opened before a restart keeps its token | None |
| `orbit web connect` | Connect fetches a ticket over `ssh <host> orbit web open --no-open` and opens that URL, as it did before the removal | None |
| A browser the server did not open | `orbit web open` on that host prints or opens a ticket URL. `--host <name>` writes it for a trusted host name, `--bind ::1` for a dashboard on the IPv6 loopback | One command per enrolment |
| A phone | An enrolled dashboard shows "Add a browser": the ticket URL for the trusted host name, as text and as a code to scan. From the laptop this goes through the forward to the server host. See [Add a browser](#add-a-browser) | One scan per enrolment |
| Desktop app | The app runs `orbit web open --no-open` for its own server and loads the ticket URL it prints. See [the desktop app](#the-desktop-app) | None |

### Add a browser

Under Fleet › Remote access, an enrolled browser on an operator dashboard mints a ticket with
`POST /api/session/ticket`. The route is inside the gate, so only an enrolled browser or the
forward socket can mint; a server without `--operator` answers 404 `press_unavailable`. The
answer is the ticket URL, the dashboard origin, the trusted host name it used, the ticket's
lifetime and the URL as a QR code path, built on the server (`mint_ticket`,
`crates/orbit-web/src/api/press_gate.rs`), so the page loads no code to draw it.

The server picks the origin the URL opens:

1. the request's own Host, when it is a trusted host name;
2. otherwise the first trusted host name, as `https://<name>`;
3. otherwise its own loopback address. The page then says that the URL opens only on that host.

For another host the page mints through the forward (`/api/on/<host>/session/ticket`), so the
URL is that host's, signed with that host's key. The ticket is shown once with its expiry and
works once; "New ticket" mints another. A browser that is not enrolled sees why it cannot add
one, and the remedy. The page reads the token's issue time against the serving host's clock (the `Date` header of
`/healthz`), not the browser's, so a token past its eight hours or from
before the upgrade counts as not enrolled on a revisit. A refused write marks the sent token as
unusable in origin storage without changing the current token, so another tab's newer enrolment
survives even when it completes during the refusal. Refusal markers remain in origin storage until
the browser's site data is cleared; the server continues to enforce every write.

### The desktop app

The app starts its server with `--operator --port 0` and reads the address it announces. For
each announced address it runs the same binary as `orbit web open --no-open --port <port>`,
with a 15-second limit, reads the ticket URL from that child's stdout pipe, and loads it
(`ticket_url`, `desktop/src/sidecar.rs`). It keeps only a URL with the announced origin and a
ticket fragment. The ticket is not in any process's arguments, not in the server's log and not
on disk. A restart gets a new port, so a new origin with its own storage, and the app fetches a
fresh ticket for it. If the command fails, the app loads the plain address: the dashboard
reads, and a write names the remedy.

A second tab or a background tab of an enrolled browser needs nothing: the token is shared
within one browser profile and origin. A private window or another profile enrols separately.

## What a forwarded press carries

No token crosses hosts.

1. The serving dashboard checks the press token, then its own `host.forward` gate, as today.
2. The write travels over the SSH stream-local forward to the remote's forward socket. The
   remote already marks such a request (`AuthenticatedForward`,
   `crates/orbit-web/src/api/write_caller.rs`) and takes its attribution from the forwarded
   session header. That mark passes the gate.
3. A write is never sent over the TCP forward. `send_forwarded`
   (`crates/orbit-web/src/api/forward.rs`) refuses first with `forward_socket_unavailable`
   (HTTP 403) when the remote has no current forward socket — no advertised socket, or a
   legacy or invalid socket — and names the cause. The remote refuses such a write as well.
4. The forward socket lives in `~/.orbit/run` (relocated from `/tmp`), and the macOS mask
   for that directory also denies a Unix-socket connection. A Linux sandbox already hides
   `/tmp`. A macOS worker's profile does not.

Without the forward socket, reads still work on every path. Writes need a remote on a current
build, started with `--operator`.

## What it stops and what it leaves open

| Caller | Outcome |
|---|---|
| A sandboxed run on the same host pressing through the dashboard, with or without a forged Tailscale header | Stopped. It can read neither the press key nor the browser profiles on the mask list |
| Another OS user on the host | Stopped |
| Another site open in the operator's browser | Stopped today by the origin guard, and still |
| A sandboxed run that writes the records directly | Not stopped. A worker's sandbox lets it write both task directories and the host store on Linux and macOS (the two goldens above). Decision requests are read from a task's history (`decision_requests_from_history`, `crates/orbit-types/src/task/decision/request/history.rs`), and script grants are a table in the store (`crates/orbit-store/src/driver/sqlite/host/schema/script_grant.rs`). A run could write an approval with no press |
| A sandboxed run that writes a provider home | Not stopped. The same sandboxes let a worker write `~/.claude`, `~/.codex`, `~/.gemini` and `~/.grok`. A hook or setting planted there runs outside any sandbox in the next session that provider starts |
| An unconfined process running as the operator's OS user, such as a desktop agent session | Not stopped, and cannot be. It can read the key, drive the browser, or run the line itself |
| A session that sets the operator override on the command line | Not stopped. The command line resolves the override before it looks for a terminal (`resolve_grants`, `crates/orbit-common/src/governance/authorization/caller.rs`). A run that declares an agent envelope is resolved as an agent first, so the override is open only to a process that hides that it is one. The audit row marks every use |
| Script running in the dashboard's own page | Not stopped. It could press before this spec and it can after |

A custom browser profile outside the sandbox mask list may remain readable.
Enrol a browser using a covered profile. Expiry bounds the validity of each token
but cannot protect other data stored in that profile.

This is an accident guard in the sense of STD-05 §R5, against every caller in the table. It
keeps an over-eager run from pressing as the operator through the dashboard. A run that sets
out to escape has the two rows above it, and no other control may be relaxed because this
guard exists.

## Alternatives rejected

| Alternative | Why not |
|---|---|
| A sign-in or a touch in front of each press | It binds a person more strongly than anything here. The operator has called it heavier than needed: one press must run the line |
| Keep the flag and close loopback to sandboxed runs | The agent CLIs need the network, and a rule for one port on one host is a new kind of sandbox rule on two platforms. It also leaves the forged Tailscale header |
| A cookie, as the removed build used | Loopback cookies cross ports. See the rule above |
| Trust the Tailscale login alone on the trusted path | A local process forges it. The origin guard says so |
| A token for each press, signed by a publisher scoped to one act | The operator has called a scoped publisher heavier than needed. One operator on his own machines needs one key for each host |
| Find the calling process from the socket and allow only a browser | Different on each platform, and a run can start a browser |
| Seal each approval with the press key, checked by whatever runs the act | It answers a run that forges an approval in the records. Such a run is a deliberate attacker, and the seal does not stop one: the same sandbox lets it write the provider homes. The operator approved this spec without it |

## Build stages

| # | Stage |
|---|---|
| 1 | Press key, ticket, token, `orbit web open`, the server's and connect's ticket URL, and the gate in a mode that checks and refuses nothing. Built ([ORB-34960]) |
| 2 | Forward: the socket in `~/.orbit/run`, the gate passed on that listener, no TCP write. Built ([ORB-34962]) |
| 3 | "Add a browser" for a phone; the desktop app; then the gate refuses, with its typed refusal. Built ([ORB-34964]) |

The gate started refusing only with stage 3, as its last change, so no browser the operator
uses lost its buttons on the way. Stage 4 of the acts design ([ORB-34865]) waits for stages 1 to 3.

## Not checked

- The claims about what a sandboxed run reaches are read from the sandbox arguments and
  golden files, not tried from inside a sandbox. The gate's refusals and enrolment paths were
  run against a live server in tests and by hand.
- A real phone scanning the code through Tailscale Serve. The trusted-host trade was run with
  the identity headers Serve would add, and the code was not decoded by a scanner.
- The desktop app's window. Its ticket fetch was run against a stand-in `orbit` binary.
- Whether a macOS worker can connect to the forward socket in `/tmp` today.
- Whether a record or a provider hook written from inside a sandbox is accepted. The binds
  were read; no write was tried.
- Whether a sandboxed run can drop its agent envelope and use the override against the
  records it can write.
- Safari. Its profile is not on the mask list. macOS guards it from other apps by its own
  rules, which were not read.
- Whether Tailscale Serve can target a Unix socket, which would let the trusted path be
  told apart from a local process.
- The removed build's code was read at the commit that added it, not rebuilt.

## Task References

- [ORB-34922] — this spec.
- [ORB-34960] — built stage 1.
- [ORB-34962] — built stage 2.
- [ORB-34964] — built stage 3 and switched the gate on.
- [ORB-34865] — the acts design whose stage 4 waits on it.
- [ORB-18488] — added the browser-session credential this spec brings back in a smaller form.
- [ORB-22808] — removed it.
- [ORB-23047] — recorded that the dashboard has no request credential.
- [ORB-28627] — added the trusted Tailscale Serve host check.
