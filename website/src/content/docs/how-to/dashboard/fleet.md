---
title: Dashboard fleet
description: "Switch the dashboard between hosts, register replicas and start pull drains from Fleet, and edit configuration in Settings."
reader: "an operator who runs Orbit on more than one host, or who changes its configuration from the dashboard"
question: "how do I switch hosts, see which hosts and workspaces are healthy, register a replica, and change a setting?"
---

Switch the dashboard between registered hosts, check each host and workspace
in Fleet, register replicas and start pull drains, and change configuration in
Settings. It is for an operator who runs Orbit on more than one host or edits
its settings from the dashboard.

## Switch hosts

When the serving machine has registered other hosts (see
[Run Orbit across hosts](/how-to/multi-host/)), the left rail shows a **Host**
picker above the workspace picker. Choose a host and every panel, action, log
tail, and workspace list shows that host.

The serving dashboard reaches the host over SSH as the machine that serves
the dashboard, not your browser's machine. SSH runs without a prompt, so a
host that needs a passphrase or password reports as unreachable. The remote
dashboard is expected on port `7878`, and the remote host enforces its own
gates.

| You see | Meaning |
|---|---|
| `?host=<name>` in the URL | Selects that host and takes precedence over the browser's remembered choice. An empty `?host=` selects the serving host. |
| A version note above the panels | The host runs a different Orbit version or protocol than the serving host. This is a warning: views and actions follow what that host supports. |
| One error state in place of every panel | The host cannot be shown. The state names an error code: `unknown_host` (the `?host=` value is not registered), `ambiguous_destination` (the value is one host's name and another's machine ID), `unreachable_destination`, `process_timeout`, `host_identity_mismatch`, or `host_too_old`. **Retry** tries again. |
| `Read-only on <host>: <reason>` | Writes to another host need an [operator session](/how-to/dashboard/access/#authorization) on the serving dashboard. |

With no `host` parameter, the browser restores a remembered remote only after
host discovery succeeds and confirms that host is still registered. A remembered
value that has become ambiguous is kept, so the dashboard shows
`ambiguous_destination` rather than forgetting it. If discovery fails, the
dashboard opens on the serving host and keeps the remembered choice for a later
visit.

To add, rename, or remove hosts, and to compare their load, use
[Observe › Fleet](#fleet).

## Fleet

**Observe › Fleet** (`#fleet`) shows the serving machine's registry from
[`hosts.toml`](/reference/config/#host-registry), with each host's health and
drains. Through `orbit web connect`, that is the remote machine's registry.
The workspace selection does not filter Fleet.

Fleet has four tabs: **Hosts**, **Workspaces** (the default), **Drains** and
**Remote access**. The address keeps the selected tab (`#fleet/hosts`,
`#fleet/workspaces`, `#fleet/drains` or `#fleet/remote-access`), so a reload
or a shared link opens the same tab.

Banners about the whole page, and a notice naming each host that is down, sit
above the tabs. Select a name in the notice to open that host's drawer.

- A down host has a failed workspace reading. For the serving host, that can
  be a local read failure: if its workspace catalog cannot be read, the down
  notice can name it as unavailable before remote probes finish. The catalog
  error appears in that host's drawer.
- The notice says **unreachable** when every named host is recorded as
  unreachable, and **unavailable** when at least one named host is recorded as
  reachable with a failed reading.
- A host that is pending (being checked, never probed, or with a discarded
  reading) or marked offline is not named, even when its membership is
  unknown. On the **Workspaces** tab, its cells show the unknown symbol unless
  it reported membership.

### Workspaces

**Workspace membership** compares each workspace's owner and replica
checkouts across hosts.

- **One host.** A plain list of this host's workspaces, with role, base branch,
  ship mode and checkout. If the serving host's workspace list cannot be read,
  the list shows `Workspace catalog unavailable.` in place of its rows.
- **Several hosts.** A grid with one row per workspace and one column per host.
  Each cell holds one symbol, explained by the legend: owner, replica,
  suggested, conflict, unknown or not here.
- **Finding a workspace.** Search by workspace or host name, narrow the rows
  with **All**, **Has suggestions** or **Conflicts**, and switch between
  **Grid** and **List**. On a narrow screen, Fleet shows only the list.
- **More than 6 hosts.** The grid groups hosts by name family, so `ci-runner-1`
  to `ci-runner-5` sit under one `ci-runner` heading and show only their
  numbers. Hover a column to see its full name.
- **Scrolling and counts.** The header, the workspace column and the counts
  stay in place while you scroll. A count of `?` means Fleet cannot read that
  host's membership: the host is down, or it is pending or offline and
  reported no workspaces.
- **A host marked offline** shows `offline` under its name. Its cells show the
  unknown symbol unless it reported membership, as the cells of a host not yet
  probed do.
- **An unreachable host** shows a marked heading and a hatched column. Its
  probe error is only in its host drawer, under **Probe output**.
- **A serving host whose workspace list cannot be read** is marked like an
  unreachable host: its column is hatched with no per-cell symbol, its count is
  `?`, and the notice above the tabs names it as unavailable. Its host drawer
  shows the cause under **Probe failure**, and the membership of its cells is
  unknown, not absent.

### Register a replica from its drawer

Select a cell to open its drawer at the side of the page. For a host that does
not have the workspace, the drawer shows:

- the `orbit workspace init --role replica …` command to run in that host's
  checkout, with **Copy**; and
- the **Register here** form, only when exactly one owner reports its base
  branch and ship mode and the row has no ownership conflict. A **Not here**
  cell alone does not guarantee that either is available.

If the drawer says **Conflict**, resolve the owner claim first. If it says
**Owner details unavailable**, make sure exactly one owner reports its base
branch and ship mode, then reopen the cell.

That command-plus-form pair is the pre-submission state. Reopening the same
still-unreported cell after submitting shows the in-flight or completed
receipt under **Register here** without the terminal command and without a new
registration: the receipt is retained even when the row is now conflicting or
owner details are unavailable.

### Suggested registrations

Fleet suggests registering a workspace on a host when all of these hold:

- The host is reachable.
- The workspace has exactly one owner.
- Either the fleet has at most 3 hosts, or at least 75% of the host's
  answering peers in the same name family already carry the workspace.
- The owner reports a base branch and ship mode.
- The row has no ownership conflict.

A name family removes a trailing `-<number>` from a host name. The target
itself and peers that are down, offline, pending or unprobed are excluded from
that fraction. With no answering peers in the family, Fleet makes no
suggestion for a larger fleet.

A bar above the grid collects every suggestion:

- **Copy commands** copies them as one script with a block per host.
- **Review** lists them by host with checkboxes.
- **Copy N selected** copies the ones you keep.
- **Open** goes to a suggestion's drawer.

Copying never registers anything. Run the same script on each host with
`FLEET_HOST` set to that host's name as Fleet shows it, for example
`FLEET_HOST=mac-mini-2 sh script.sh`. A host's block runs only when
`FLEET_HOST` names it, so with the variable unset or naming another host the
script registers nothing.

Each line changes to the owner's checkout path and registers there, and does
nothing if that directory is missing on the host. When Fleet could not read the
owner's checkout path, the registration is a comment: change to the checkout
on that host and run the command yourself. You can also register one workspace
at a time from its drawer.

### Start pulling on a replica

After registering a replica from its drawer, the readiness report shows
**Start pulling (1h)**, unless the target refuses the workspace with a typed
code (see [When the report cannot be read](#when-the-report-cannot-be-read)).
Registration does not start a drain. To start one on an existing replica, open
its **replica** cell and use the same button below its readiness report;
**Check again** rereads the report.

If Fleet detects an ownership conflict after registration succeeds, the receipt
and readiness result remain visible while Fleet withholds the pull command and
**Start pulling (1h)**. Once the owner claim is resolved and Fleet no longer
marks the row as conflicting, the controls return unless readiness has a typed
refusal.

On a row that is already conflicting, the drawer offers no new registration
and no suggestions. The replica cell still shows its readiness report, but
Fleet withholds the pull command and **Start pulling (1h)** while the conflict
remains.

Starting a pull requires an [operator session](/how-to/dashboard/access/#authorization).
On success, the report shows the run state and selector, with the run ID linked
to that run as the receipt.

If Fleet cannot confirm whether a start succeeded, it marks the outcome as
unknown: the target may already have started the pull, and Fleet does not
retry the request. Open that target's **Run history** and check this
workspace's runs before choosing **I checked, start again**. That
acknowledgment permits another start request, which can queue another window
behind the first. If a started receipt has no run ID, its end cannot be read
from the row either; check the target's run history before starting again.

An info icon at the end of the receipt line holds the start's `Warning:` and
`Note:` lines, one per line. Open it on hover, focus or tap to read them in
full. After the run ends, the receipt reads as the last run and keeps the
icon. A start that returned neither has no icon, and its receipt shows only the
run and its link.

A replica whose `workflow.required_validation_commands`,
`review.baseline_commands` or owner-decided `pr.*` settings differ from the
owner's gets a `Warning:` that names each setting that differs. Each claim
captures the owner's values and its leaf uses those; the replica's own apply
only to a claim from an older owner. To clear the warning, copy the owner's
values into the replica's `.orbit/config.toml` and start a new pull. Read the
values on the owner, one key at a time:

```bash
orbit config get workflow.required_validation_commands
orbit config get review.baseline_commands
orbit config get pr.title_template
```

`orbit doctor` on the replica reports the same comparison for the latest drain
in its `pull-gates` check. Older records report less: if the owner reports no
validation gates, the warning says to upgrade the owner or make the same copy,
and no setting is compared. If a drain recorded no owner `pr.*` settings (from
an older owner or follower build), it compares at most `pr.required_fields`
beside the two command lists; no warning does not show that the others match. The
[distributed drain guide](/how-to/distributed-drain/#how-it-fits-together)
describes why a replica runs the owner's checks.

### When the report cannot be read

If the readiness report cannot be read, Fleet shows the reason. What the pull
controls do depends on the reason and on whether the row is in conflict:

| The reason is | Row without a conflict | Conflict row |
|---|---|---|
| A host that does not serve the report, or a read that failed or timed out. | Keeps the pull command and **Start pulling (1h)**. | Shows the uncoded error with the owner-claim note and offers neither pull control. |
| A typed code (`not_replica_checkout`, `unknown_workspace` or `workspace_unavailable`), such as a checkout that was removed or went inactive since the grid loaded. | Shows the refusal reason and withholds both controls. | Shows the refusal reason, withholds both controls and retains the owner-claim note. |
| An unknown workspace answered by a target on an older build, with its message but no code. | Cannot be told from a failed read, so keeps the pull command and **Start pulling (1h)** until that target is updated. | Withholds both controls while the conflict remains. |

### When a registration is retired

A registration can also be retired after it succeeds. Once Fleet has seen the
target carry the workspace as a replica, a later probe that answers without the
workspace marks the registration as lost while Fleet is reading the readiness
report.

- A later probe that sees the target as a replica clears that mark, and an
  inconclusive probe leaves it unchanged. An offline or unreachable probe alone
  does not mark the registration as lost.
- When the read settles, Fleet retires the registration while the mark is
  still set: replica → answering absence → unknown retires even when the
  pending read returns a report, while replica → answering absence → replica
  keeps the completed receipt and readiness report.
- After retirement, the cell returns to fresh registration: the command and
  **Register here** form again, where the row allows them.

### Hosts, Drains and Remote access

![Fleet's Hosts tab with Fleet tabs above compact host rows, unreachable hosts first and the local host last.](../../../../assets/dashboard/dashboard-hosts.png)

The screenshot shows a demo registry. Its `.invalid` SSH targets are
intentionally unreachable examples; the six remote hosts appear before
`local-demo`.

**Hosts** shows each host as a card with its machine ID, SSH target, task
prefix, and Orbit version, and with CPU, memory, disk, and I/O readings. A host
shows `Reading telemetry…` until its first readings arrive, and an unreachable
host shows its state instead of readings. A host that has not been probed is
never read, so it shows `Telemetry unavailable` without waiting.

With more than six hosts, the cards become compact rows:

- A row shows the host name and state with health readings or their status.
- Rows also show Orbit version and task prefix only when the Fleet pane is
  wider than 1,000 px; those fields are hidden at 1,000 px or less.
- At 640 px or less, only the CPU meter or telemetry status remains alongside
  the host name and state.
- Unreachable hosts appear first. Select a row to open its drawer for Orbit
  version, task prefix, machine ID, and SSH target.

**Drains** lists the live owner and pull drains across the hosts. It omits
queued windows and any host whose drain reading is unavailable.

- `Checking drains…` is the tab's empty loading copy while any host reading is
  still pending.
- Once reads settle, `No live drains.` appears if no live drain was reported.
  Unavailable readings are omitted, so this empty state can appear even when
  some drain reads failed or a host was unreachable.

**Remote access** holds the remote connections and refusals of this dashboard.

The drawer shows facts (identity, reachability, protocol fingerprint,
compatibility, workspaces), plain-language probe failure details with cause,
the raw error under **Probe output**, and drain diagnostics. Health readings
(CPU, memory, disk, and I/O) stay in the list; the drawer does not repeat them.
Opening the page and **Reload** probe every host. **Reload** also rereads the
registry.

- **Add host** takes an SSH target and an optional name. Saving probes the
  host and registers its identity, as `orbit host add` does. It writes
  nothing on the remote.
- **Rename** and **Remove** appear in the drawer of each remote host. Rename
  changes only the name in the registry entry. **Remove** asks for
  confirmation. A `host_in_use` refusal lists the replica checkouts and pull
  drains that depend on the host and offers a separate force confirmation,
  which removes their route.

Use the host picker to switch the dashboard to a registered host.

Add host, Rename and Remove need an [operator session](/how-to/dashboard/access/#authorization).
Without one, the page is read-only.

The local host cannot be removed or renamed here. If `hosts.toml` fails
validation, a banner shows the error and the last valid list stays visible
until you repair the file. For host setup and error codes, see
[Run Orbit across hosts](/how-to/multi-host/).

## Settings

**Settings** groups configuration by topic:

| View | Shows |
|---|---|
| **Workflow** | Shipping, crew routing, task pilot, recovery, and steering settings. |
| **Execution** | `execution.*` settings and resolved paths. When this workspace sets execution policy, a warning explains that `execution.*` keys in the global file are not inherited. |
| **Review** | Review layers, `review.timing`, reviewer pools, and before-landing settings. |
| **[Crews](#crews)** | The crew table. |
| **Machine** | Machine identity, auto-concurrency, resource throttle, and `tasks.id_start`. Edits write `~/.orbit/config.toml` only. |
| **Other** | Keys no other Settings page shows, workspace cleanup, and the raw TOML files. |

Every page starts with one bar that holds its controls and **Reload**. On
**Workflow** the bar jumps to a section, searches the settings, and expands
or collapses every section. On a screen 760px or narrower, every page but
**Crews** opens as a list of its sections: tap a heading to open it, or use
**Expand all**. A link that names a setting opens that setting's section.
Each row shows the key and its description, the
effective value with what the key accepts and the value underneath it, the
source of the value (**Default**, **Unset**, **Workspace**, **Global**, or
**Environment**), and **Edit**. A key you cannot change here shows
**Read-only** with the reason.

The muted line beneath a row's effective value shows its accepted form and
lower-layer values. Only a lower-layer list of rules is summarized by its
entry count; other lower-layer values, including key/value tables, are
printed in full on the row. **Edit** opens the full values at each layer
and the value you would get if the setting were removed.

Table values show their first three rules in the row, with **N more** for the
rest. A rule with a long path list has its own **N more paths** disclosure
after the first three paths. This per-rule disclosure is separate from the
outer **N more** control for the remaining rules.

Routines, auto-task definitions, and the workspace registry (`base_branch`,
`ship_mode`) are not editable here; **Workflow** shows the registry values
read-only. Writes need an
[operator session](/how-to/dashboard/access/#authorization).

### Edit a value

1. Click **Edit** on a row. The drawer shows what the key accepts, the value
   at each layer, and **if removed**, the value you fall back to.
2. Choose where to save: **This workspace (.orbit/config.toml)** or **Every
   workspace on this machine (~/.orbit/config.toml)**. Machine rows and
   global-only keys save to the global file.
3. Enter the value. Lists take one item per line, and tables take a JSON
   object. The drawer previews the matching `orbit config set` command.
4. Click **Save**. A refused value leaves the drawer open with the error.

If the workspace has no config policy layer yet (a file containing only
`[plugin_enablement]` toggles does not count), a workspace write offers
**Seed from global** (`--seed-from-global`) and **Start empty** (`--fresh`)
in place of **Save**. Creating the file changes execution inheritance: **Seed
from global** copies the global policy, and **Start empty** uses built-in
security defaults.

**Remove workspace value** deletes the workspace entry without the guarded
check below, so check **if removed** first.

### Remove values that repeat a fallback

To tidy the whole workspace file, open **Other**. **Keys that only repeat the
global or built-in value** lists the workspace values that match their removal
fallback. Treat each one as a candidate, not a promise.

**Remove all N workspace values** sends a guarded removal for each candidate.
The server does not compare with the values the page loaded. It re-resolves
each key under the config write lock and checks the current effective value
and the current removal fallback. It refuses a key, and keeps that key's entry,
when:

- the removal would change the effective configuration: the current value
  differs from the current fallback, the fallback is unknown, or the key no
  longer resolves from this workspace file; or
- the removal would drop the workspace policy layer.

So a value and fallback that both changed after load are removed when they
still match and the policy layer stays. For example, a workspace file whose
only other content is `[plugin_enablement]` no longer counts as a policy layer
once its last dotted key is removed. The refusal is reported with the server's
message, and the other keys are still removed.

### Crews

**Crews** lists each crew and marks the one named by
`workflow.default_crew`. You can add, edit, and delete crews inline, with two
refusals:

- You cannot delete a crew that a key still names.
- A file that defines any `[crews.*]` table must resolve
  `workflow.default_crew` within itself. Adding the first crew to a file with
  no default crew is refused.

