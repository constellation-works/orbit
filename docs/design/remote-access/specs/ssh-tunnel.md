---
type: design
summary: "Spec: Orbit Web SSH Local Forward"
last_validated: 2026-11-15
tags: [remote-access]
created_date: 2026-07-02
---

# Spec: Orbit Web SSH Local Forward

orbit web connect <ssh-host> exposes a remote machine's loopback Orbit Web server through a foreground SSH local forward. It attaches to an existing healthy server when possible and starts one only when necessary.

This implementation lives entirely in orbit-web: connect.rs owns Web-specific command construction, health probing, browser behavior, and shutdown; ssh_tunnel.rs owns the SSH child, forwarding arguments, port selection, readiness polling, exit classification, and teardown.

It is not used by MCP. MCP remote mode uses direct ssh -T stdio with no -L forward, Web health endpoint, attach probe, TCP listener, or PTY.

## Establishment

1. Select the local port. An explicit --port must be free. Otherwise prefer 7878 and fall back to an ephemeral port.
2. Start a probe child with:

       ssh -N -o ExitOnForwardFailure=yes <bind marker options> -L 127.0.0.1:<local>:localhost:<remote> -- <host>

3. Wait until the probe reports that it bound the local forward, or until it exits. OpenSSH binds `-L` only after authentication, so passphrase, password, and 2FA time is not part of the attach budget. An exit before that report is a connection failure, not "nothing is running". There is no separate authentication deadline; Ctrl-C cancels a stuck prompt.
4. Once the bind is reported, poll HTTP GET /healthz on the local port for up to five seconds. Those five seconds are one deadline for every poll. The socket timeout bounds a single idle read, so a peer that keeps sending status bytes cannot stretch the wait. The status line is at most 8 KiB; a longer line, or a line that never completes, is not healthy. Cancelling during a poll stops it and reaps the SSH child this process owns.
5. If the response status is 200, retain the probe child as an attached tunnel. No remote command is sent.
6. If the probe times out while SSH remains alive, stop it and start:

       ssh -tt -o ExitOnForwardFailure=yes <bind marker options> -L 127.0.0.1:<local>:localhost:<remote> -- <host> "<remote command>"

7. By default, the remote command is `orbit web serve --no-open --operator --port <remote>`. `--no-operator` omits `--operator`. It may include a POSIX-quoted `--workspace` and the compatibility `--global` flag.
8. Poll /healthz for up to 30 seconds, consulting it only once this child has reported its bind. The same total deadline and 8 KiB status-line bound apply.
9. Once ready — attached or spawned — fetch a press ticket over a separate SSH command, `ssh -o BatchMode=yes -o ConnectTimeout=10 -- <host> "orbit web open --no-open --port <remote-port>"`, and take the ticket from the fragment of the URL it prints. This runs whatever `--no-operator` says; because SSH runs in batch mode, a host that prompts at every login sends no ticket. With a ticket, open the ticket URL, or print it (as `Enrol a browser for writes, once, within five minutes: <ticket-url>`) when local `--no-open` was requested. Without a ticket — an older remote, a host with no press key, or a failed fetch — fall back to the plain local URL: open it, or, with `--no-open`, print nothing for it. A ticket URL that cannot be opened through the local launch file likewise falls back to opening the plain URL.

After a healthy attach, connect may `GET /api/routines` to decide the operator-capability notice. That read uses the same 8 KiB status-line and header caps, a 1 MiB body cap, and its own five-second total deadline. An oversized or unfinished body is ignored and the notice is skipped.

A forward can exist while no service listens behind it, so SSH startup alone never proves readiness.

## Bind report

The local port is free between selection and SSH's bind, so a listener on it does not prove the forward is SSH's. Each child therefore gets `-o ControlPath=none -o PermitLocalCommand=yes -o "LocalCommand=echo > '<marker>'"`, where `<marker>` is a file in a fresh directory only the current user can write. OpenSSH runs `LocalCommand` through the user's shell after it has bound every `-L` listener; with `ExitOnForwardFailure=yes`, a port another process took makes it exit 255 instead. Until the marker exists, nothing connects to the port.

`ControlPath=none` keeps the child from handing the forward to an existing multiplexing master, which would own the listener, never run `LocalCommand`, and keep the forward after teardown. These children replace any `LocalCommand` from the operator's SSH config.

## Security invariants

- The local -L listener is explicitly bound to 127.0.0.1, and its target is remote localhost.
- The remote Web process separately enforces its own loopback bind.
- SSH supplies authentication, encryption, and host verification, and so decides who can reach the forwarded local port. Orbit Web adds no token or ACL to the tunnel boundary itself; the remote dashboard's press gate applies to the requests that arrive through it instead.
- The dashboard API includes writes. On every remote dashboard, with or without `--operator`, every unsafe `/api` request through the forwarded port needs a press token from an enrolled browser or must arrive on the owner-only forward socket (the ticket exchange excepted) — access to the port alone grants no write. The remote's `--operator` decides what that enrolled browser may do, never whether enrolment is required.
- ExitOnForwardFailure=yes prevents the remote command from continuing when SSH cannot establish the forward.
- The remote command always includes --no-open.
- Every shell-interpolated selector is POSIX-quoted.

The explicit 127.0.0.1 listener keeps the local forward loopback-only independently of the OpenSSH GatewayPorts default.

The Origin middleware remains browser-CSRF mitigation only and does not strengthen this tunnel boundary.

## Ownership and teardown

Attach mode owns only the local SSH forward. Closing it cannot signal the pre-existing remote Web process because no remote command was started.

Spawn mode uses -tt with null stdin. Terminating the local SSH child closes the PTY-backed remote session, causing the orbit web serve process started by that session to receive hangup and exit.

SshTunnel owns the child through RAII. Drop or explicit shutdown sends SIGTERM, waits briefly, then sends SIGKILL when needed. connect returns on Ctrl-C, SIGTERM, or child exit.

## Option behavior

- --port selects the local forwarded port.
- --remote-port selects the remote Web port and forward target.
- --workspace affects the remote server's default workspace only, and only when this invocation spawns it. A top-level --root is rejected: connect reads no local Orbit data directory.
- --global is forwarded in spawn mode for compatibility with older remote binaries; current Web serving is always multi-workspace.
- --no-open controls only the local browser: with a fetched press ticket it prints the ticket URL instead of opening it, and without one it prints nothing (step 9).
- --no-operator leaves operation controls read-only when this invocation spawns the remote server; an attached server keeps its existing capability. It does not skip the press-ticket fetch.

Attach mode sends no remote command, so --workspace and --global cannot reconfigure an existing server.

## Failures and accepted races

- SSH exit 127: orbit is missing from the remote non-interactive PATH.
- SSH exit 255: host, authentication, configuration, or network connection failed.
- Other early exit: report the remote Web command and status.
- Probe timeout: not an error; proceed to spawn mode. The five seconds start when the child reports that it bound the forward, not when the probe process starts. One poll cannot run past the time still left.
- Spawn readiness timeout: fail and tear down the SSH child. The 30 seconds are a total deadline with the same 8 KiB status-line bound.
- Local port selection is a time-of-check/time-of-use race. If another process claims the port first, SSH exits 255 on its failed bind and no bind is reported, so that listener is never probed or attached as the tunnel. The dashboard's unattended host forward can reallocate a proven bind collision — from the initial probe or from the spawn child that reuses its port — within its original deadline ([host-forward.md](./host-forward.md#tunnels)); foreground `web connect` continues to surface it. No caller replays a remote command after a spawn failure that followed a bind: the proven bind exit happens before SSH opens the remote session, so that command never ran.
- Two simultaneous connects can both miss an absent server and try to spawn; one remote bind may fail. This is surfaced rather than hidden.

The command requires a reachable remote host and a foreground tunnel. It provides no reconnect, offline view, replication, or cross-machine merge behavior.
