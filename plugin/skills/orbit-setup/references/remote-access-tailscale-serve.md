# Remote access: Tailscale Serve

## Contents

- [Set it up](#set-it-up)
- [Identity and origin boundary](#identity-and-origin-boundary)
- [Restart and verify](#restart-and-verify)

Use this to open the dashboard from another tailnet device, such as a phone
with a browser and no SSH client. For a machine you reach over SSH, use
`orbit web connect`.

Tailscale Serve is the
front door: it publishes a tailnet HTTPS name, forwards it to the local port and
sets the signed-in tailnet login on each request; Orbit admits that name only
for the logins you list.

## Set it up

On the machine running `orbit web serve`:

```bash
tailscale serve --bg 7878
orbit config set --global machine.web.trusted_hosts '["<node>.<tailnet>.ts.net"]'
orbit config set --global machine.web.trusted_logins '["<tailnet-login>"]'
orbit config set --global machine.web.public_url 'https://<node>.<tailnet>.ts.net'
```

Use the HTTPS name `tailscale serve status` prints and the tailnet user's login
as `tailscale whois` shows it. The same keys are under **Settings › Machine**,
**Remote access** group.

- `machine.web.trusted_hosts` lists DNS names only: lowercase, no scheme, no
  port; not an IP address or `localhost`.
- `machine.web.trusted_logins` lists the tailnet logins admitted through those
  hosts, matched exactly. Required whenever trusted hosts is set;
  `orbit web serve` refuses to start with hosts and no logins.
- `machine.web.public_url` is the HTTP or HTTPS origin readers use for this
  machine's dashboard links, with no path, query or fragment: the Serve origin,
  or `http://localhost:<port>` for a local server or `orbit web connect`
  tunnel. It admits no request; only the two lists do.

## Identity and origin boundary

A request through a trusted name is admitted only when all hold:

- Its `Host` is that name, on port 443 or with no port.
- It carries exactly one `Tailscale-User-Login` header, with a login in
  `trusted_logins`.
- When it carries an `Origin` header, or its method is `POST`, `PUT`, `PATCH` or
  `DELETE`, the `Origin` is exactly `https://<that name>`.
- When the browser sends `Sec-Fetch-Site`, it is `same-origin` or `none`; this
  covers the shell and assets as well as the API.

Any other request gets `403` with `cross-origin requests not allowed`.

The login check is only as strong as the listener's reach:

- Tailscale Serve strips any client-sent `Tailscale-User-*` header and sets it
  for tailnet users only; Funnel and tagged-device requests carry no login
  header and are refused. Keep Funnel off for this port anyway; the Remote
  access panel warns when it is on.
- The header is trusted because the listener stays on loopback: any local
  process can send it, the trust loopback requests already get. The dashboard
  refuses non-loopback binds, so put no proxy in front that forwards outside
  traffic.
- A trusted login gets no operator capability of its own, only what
  `orbit web serve` grants, and a write needs an enrolled browser. Start with
  `--operator` only when these logins should change state, and list only
  logins meant to operate it.

## Restart and verify

The trusted host and login keys are read once at startup; restart
`orbit web serve` after changing them. A saved host list with no login keeps
the server from starting: add a login, then restart.

1. In **Observe › Fleet › Remote access**, the policy matches the names
   and logins you set, with no warning. If it says saved keys differ from the
   running policy, restart.
2. The **Serve** fact routes this name to this dashboard's port. A warning means
   Serve sends an untrusted name here (every request refused), a trusted name
   is not served, or Funnel is on.
3. Open the HTTPS name from the other device and confirm the dashboard loads;
   **Remote connections** then lists that device with recent requests.
   **Remote refusals** groups the last 24 hours by reason, such as no Tailscale
   login or an unlisted login.
4. On an `--operator` server, enrol the device with **Add a browser** and open
   its URL there within five minutes.

The same status is available from a local shell; loopback requests are not
counted and need no headers. Use the dashboard's port, 7878 by default:

```bash
curl -s http://127.0.0.1:7878/api/remote-access
```

Check `restart_required` is `false` and `tailscale.handlers` lists the name and
port you set.
