---
title: Host onboarding — Design
owner: claude
created_date: 2026-11-29
updated_date: 2026-11-29
last_validated: 2026-11-29
status: Accepted
feature: host-onboarding
doc_role: design
type: design
summary: The membership view, the replica readiness report, the register action run by the target host through the host forward, and the authority, audit and credential boundary of each.
tags: [host-onboarding, dashboard, host-registry]
paths: ["crates/orbit-web/**", "crates/orbit-core/src/app/**", "crates/orbit-cli/src/command/workspace/**"]
related_features: [host-registry, remote-access, distributed-drain, user-interface]
related_artifacts: [ORB-30319]
---

# Host onboarding — Design

The owner approved this design [ORB-30319] on 2026-11-29; the membership view [ORB-30349], the readiness report [ORB-30350] and the register action [ORB-30351] and the pull start [ORB-30352] are built. It covers making a registered host a replica of a workspace from the dashboard, and seeing which hosts have joined which workspaces. It does not cover installing Orbit on a host, cloning a repository, creating an owner checkout, or removing a replica. Those stay with the command line ([section 9](#9-concerns--honest-limitations)).

The request offered three scopes: a full flow, a status view only, or the command line only. This design is the full flow, built in four steps with the status view first ([decisions](4_decisions.md#the-full-flow-view-first)).

## 1. What existed before the build

- **Registration was a command-line operation with no network step.** `orbit workspace init --role replica --owner <machine-id>` wrote the workspace and checkout rows in this host's registry, bound the checkout in its coordination store and seeded `.orbit/`. It never contacted the owner. Its logic lived in the command-line crate, so no other surface could call it until [ORB-30351] moved it into `orbit-core`.
- **The dashboard read workspaces and could not register one.** `/api/workspaces` was a `GET`; `POST /api/workspaces` was added by [ORB-30351].
- **The Fleet view knows each host's workspaces.** `GET /api/hosts` returns, for each reachable host, its workspaces with `role`, `owner_machine_id`, `base_branch` and `ship_mode`. The Fleet view also renders the membership view across hosts [ORB-30349].
- **One dashboard can act on another host's dashboard.** `/api/on/<host>/<path>` forwards a request to that host's own `orbit web serve` through an SSH local forward. An unsafe method needs the serving dashboard's operator session. The remote answers from its own stores under its own gates. Each tunnel checks the remote's `machine_id` first ([host forward](../remote-access/specs/host-forward.md)).
- **The dashboard can already start a pull drain.** `POST /api/workflows/auto` with a `pull` selector submits it through the replica's pull path, as `orbit run auto --pull` does.
- **Readiness was spread over several commands until the replica readiness report [ORB-30350] read them in one.** Before it, `orbit doctor` held the rows `hosts`, `forge-remote`, `provider-auth`, `clock-unit` and three `pull-*` rows, and the owner probe (`orbit.drain.probe`) said whether the owner admits this replica; `orbit run auto --pull` runs that probe before it submits. Doctor cannot be run against another host from the command line, but `/api/doctor` can be read through the forward.

## 2. The membership view

Fleet is split into four tabs: **Hosts**, **Workspaces** (the default), **Drains** and **Remote access** [ORB-30787]. The selected tab is kept in the URL fragment (`#fleet/<tab>`), so it survives a reload. Page-wide banners and the unreachable-host notice sit above the tabs. Workspaces holds the membership view: one row per workspace and one column per registered host, including the serving host.

| State | Meaning |
|---|---|
| `owner` | This host owns the workspace |
| `replica` | This host has a checkout registered as a replica of the owner in this row |
| `suggested` | Not registered, and the suggestion rule below offers it |
| `conflict` | This host's claim is part of a conflict in the row |
| `not here` | The host answered and has no checkout of this workspace |
| `unknown` | The host is down; is pending or marked offline with no reported membership for this workspace; or is the serving host whose workspace catalog cannot be read |

- **One host.** The view is a plain list of the serving host's workspaces, with role, base branch, ship mode and checkout. It has no grid, legend or filters.
- **Two or more hosts.** A grid with one legend symbol per cell and no text or commands inside a cell. The legend lists only the states present. Above it are a search box (matching workspace and host names), **All**, **Has suggestions** and **Conflicts** filters, and a **Grid**/**List** toggle. List shows each workspace with its hosts as chips and is the only layout below 640px. Conflict rows sort first.
- **More than 6 hosts.** The grid becomes compact. Hosts are grouped by name family (the name without a trailing `-<number>`), so a column header shows the family once and each host by its number. Hovering a column reveals its full name. The header row, the workspace column, the count column and the count row stay sticky while the grid scrolls. The count column counts owners and replicas. The count row shows `?` for a down host, a pending or marked-offline host with no reported workspaces, or the serving host when its workspace catalog cannot be read. A pending or marked-offline host with reported workspaces shows a numeric host-level count of its reported owners and replicas; cells for workspaces it did not report remain `unknown`.
- **An unreachable host appears once.** Its column header is marked and its column hatched, and the notice above the tabs names it. The raw probe error appears only in the host drawer, behind a **Probe output** disclosure.
- **An unreadable serving-host catalog appears once, as an unreachable host does.** The serving host is reachable, so the notice above the tabs says *unavailable*, not *unreachable*. Its column is hatched, its count is `?`, and its membership is unknown. Its row's `error.code` is `workspace_catalog_unreadable`, and its host drawer shows the cause. A one-host list reads `Workspace catalog unavailable.`
- **Marked offline.** The header shows `offline` under its name, so the mark does not rely on color. Its cells show reported membership or the `unknown` symbol, without an error. The probe still runs and may return membership.
- **Unknown cells.** Pending and marked-offline hosts retain any owner/replica membership they reported. For these hosts, a cell with no reported membership shows the hatched `unknown` symbol, distinct from `not here`. An unreachable host's column remains hatched and shows no per-cell symbol. A serving host whose workspace catalog cannot be read gets the same treatment, so none of its cells reads `not here`.
- **Workspaces badge.** When membership is unknown and no workspace rows were reported, the badge is unavailable; when rows exist alongside an unknown host, it shows the reported count and says that it covers only hosts that answered. With all hosts answering, it shows the numeric count, including `0` when no rows were reported.
- **Source.** The rows of `GET /api/hosts`. The view is a second rendering of data the Fleet view already loads, so it changes no stored state.
- **A cell opens a side drawer** that does not push the page. The drawer for a replica cell shows its readiness ([section 3](#3-the-replica-readiness-report)) and its pull step.
- **The drawer for a `suggested` or `not here` cell shows the command to run on that host,** complete with the owner's registered name, id, base branch and ship mode: `orbit workspace init --role replica --name <n> --owner <id> --base-branch <b> --ship-mode <m>`, to be run in the checkout. It also holds the register form ([section 4](#4-the-register-action)). Passing the registered name keeps the replica on the owner's logical workspace ID even when its checkout directory has a different name. The host's workspace row carries `name`, `base_branch` and `ship_mode` for it [ORB-30349]. A legacy row with no `base_branch` resolves to `main`, and a missing `ship_mode` resolves to `pr`, so a reachable older owner still provides both values. `Owner details unavailable.` appears when no single owner row supplies both values in a non-conflicting cell. That command-plus-form pair is the pre-submission state. Reopening the same still-unreported cell after a submission keeps the in-flight or completed receipt under **Register here** without the terminal command and without a new registration, even when the row is now conflicting or owner details are unavailable.
- **Suggestions.** A cell is suggested when the host is reachable, the row has exactly one owner, and either the fleet has at most 3 hosts or at least 75% of the answering hosts in the host's name family carry the workspace ([decisions](4_decisions.md#suggest-a-registration-only-where-the-fleet-already-agrees)). All suggestions are offered in one bar above the grid. **Copy commands** copies one script with a block per host, each guarded by `FLEET_HOST` so it runs only on the host it names; a registration with an unknown checkout path is a comment. **Review** opens a drawer listing them by host with checkboxes, **Copy N selected** and an **Open** link to each cell's drawer. Batch handling only copies commands: registration from the dashboard stays one workspace at a time.
- **A row with two `owner` cells, or a replica naming an owner that is not in the row,** is marked as a conflict. Such a row has no suggestions. The view reports the conflict and offers no register action, so the drawer of an unregistered cell with no submitted registration shows neither the command, the form nor `Owner details unavailable.`. A cell with a retained receipt instead keeps its **Register here** receipt and offers no new registration command. A replica cell in such a row can still show a successful readiness report, but withholds both the pull command and Start until the conflict clears.

## 3. The replica readiness report

One read answers "can this replica pull work": `GET /api/workspaces/<id>/replica-readiness` on the replica, and `orbit workspace readiness [--json]` for the same report at a terminal. The serving dashboard reads it through the forward.

The readiness owner preflight shares one five-second deadline across discovery
and both contract probes. When the deadline expires, the replica closes the
SSH session and returns a failed `owner-probe` row alongside the other results.

Each row reports the relevant readiness evidence; the drain row also verifies the recorded worker process identity.

| Row | Produced by | Passes when |
|---|---|---|
| `registered` | the registry | the checkout is a replica and names an owner |
| `owner-host` | doctor's `hosts` row, judging the selected owner alone | this host has a host entry for the owner, reaches it, and matches its protocol; another owner's skew or absence does not count against this replica, and `orbit doctor` still reports every host |
| `owner-probe` | `orbit.drain.probe` | the owner admits this replica |
| `forge` | doctor's `forge-remote` row | a workspace that delivers by pull request has a Git remote naming a network host |
| `providers` | doctor's `provider-auth` rows | never reports `pass`: `provider-auth` emits only warning rows for active pull-drain exclusions or inspection errors, so the row reports `skipped` whenever no exclusion is active (before, during, and after healthy drains) and `warn` on exclusions or inspection errors |
| `clock` | doctor's `clock-unit` row | the scheduler unit is installed, matches this binary and is armed, so pending settlements retry |
| `pull` | doctor's `pull-gates`, `pull-protocol` and `pull-settlements` rows | the last pull drain matched the owner's protocol, `workflow.required_validation_commands`, `review.baseline_commands` and owner-decided `pr.*` settings, and owes no delivery; skipped before the first one |
| `drain` | the replica workspace's running pull-drain records, worker process identities and stored state; the report retains the public `fleet-drains` check label | informational: whether a pull window is verified live; unknown liveness or worker identity warns only when no verified live window is found, and exited workers do not count |

The report scans running pull-drain records until it finds a worker whose PID
is alive and whose saved process-start identity matches. If it can read that
worker's stored state, it reports `pass`, even when another running record has
unresolved liveness or identity. If the scan exhausts the records without a
verified live window, unresolved liveness or identity reports `warn`; if all
running workers have exited, or there are no running records, the row is
`skipped`.

Asked of a checkout that is not a replica, the read refuses. A fresh checkout that was never initialized on the host, with no local or task-registry state, fails the write-free open first, with the `workspace_error` that tells the operator to run `orbit workspace init`, so the report never runs. A checkout that was initialized and then deregistered (`orbit workspace remove` removes the registry entry only) keeps its local state, so the open succeeds and the report refuses it with `not_replica_checkout` naming the role `unregistered`; its diagnostic names `orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>`. Reuse the original name supplied to `--name`; when the checkout was initialized without `--name`, its directory name is the original workspace name. An initialized owner is refused with `not_replica_checkout` naming its role `owner`. The dashboard route `GET /api/workspaces/<id>/replica-readiness` takes a registered workspace ID. Its refusals below come before any workspace opens:

| Registration | Answer |
|---|---|
| Unknown ID | 404 `unknown_workspace` |
| Retained but inactive, such as a checkout whose path is gone (`GET /api/workspaces` lists it with `status: "invalid"`) | 400 `workspace_unavailable`, whatever its role; an inactive owner is not refused with 409 |
| Active owner | 409 `not_replica_checkout`, naming role `owner` |
| Active replica, initialized | the report |
| Active replica, never initialized | 500, with the setup step the open fails with |

The report only observes (STD-01 §R31). Both surfaces open the workspace write-free, as bare `orbit doctor` does: nothing is created, migrated or reconciled, the invocation writes no audit row, and the report answers from a read-only data directory. A store that was never initialized fails the open with its setup step. A replica registered but missing its host audit database is refused naming that store and `orbit task list`, the writable command that creates it. A missing task registry is refused the same way only when no task partition exists, which is first-time setup. When partitions remain, the registry was lost, and the refusal names the recovery instead: restore the registry from a backup, or rebuild it with `orbit task reindex` and `orbit workspace init --force --task-id-start` ([registry-loss procedure](../task-migration/1_overview.md#recovering-a-lost-task-registry)). It never presents `orbit task list` as that recovery, because a listing recreates the registry with its id high-water mark unknown. Every refusal creates nothing, and a store that exists but cannot be read keeps its own error. The dashboard refuses a non-replica from the registry's role before it opens anything, and on a cold runtime cache it reads through a write-free open that it does not cache.

Each row carries `state` (`pass`, `warn`, `fail` or `skipped`), the check's own message, and `fix`: the exact command, when one exists. The operator runs fixes that touch credentials or system units ([section 6](#6-credentials-and-what-runs-on-another-host)).

## 4. The register action

### One operation, two surfaces

The body of `orbit workspace init` for a replica moves from the command-line crate into `orbit-core` as one operation. The command calls it and keeps its flags, output and exit codes. The dashboard calls the same operation through a new route. There is no second implementation of validation or writes, as with the host commands.

### The route

`POST /api/workspaces` on the host that will hold the replica:

| Field | Meaning |
|---|---|
| `root` | Absolute path of an existing checkout on this host; `~/…` names one under this host's home directory, which is how the form's prefill reaches the target |
| `owner` | The owner's `machine_id` |
| `workspace` | The workspace id, name, base branch, ship mode and Git remote, as the owner records them; the remote is what the `origin` check compares |
| `owner_ssh` | Optional. The SSH target this host uses to reach the owner, when it has no host entry for the owner yet ([section 5](#5-the-owners-host-entry)) |
| `dry_run` | Validate and report; write nothing |

- **Only a replica.** The route refuses `role: owner`. Creating a workspace stays a command-line act.
- **Validation before any write.** `root` exists and is a git work tree; its `origin` matches the workspace's remote; the path is not registered already; the owner is not this host. A checkout with no `origin` is refused here, though the command line allows it, because the dashboard has nothing else to tell a wrong directory from a right one.
- **Same registration twice is not an error.** A request identical to the existing registration answers with it and writes nothing. Any other request against a registered path is refused. The route has no `force`.
- **`.gitignore`.** The operation adds `.orbit/` to the checkout's `.gitignore` when it is not ignored, as the command does. `dry_run` says whether it will, since that leaves a tracked file modified.
- **The optional extras stay with the command.** MCP client config, agent rules, the browser kit and presets write into the checkout or install software. The flow offers none of them.

### From the serving dashboard

The form opens in the drawer of an unregistered cell with the host and the workspace fixed. The operator gives the checkout path, prefilled with the owner's checkout path under this host's home directory. The prefill and the remote come from the owner's `GET /api/workspaces`, which lists each checkout's path home-abbreviated and the workspace's `git_remote` after `redact_git_remote`. That projection strips credentials (`https://***@github.com/example/orbit.git` still names the repository) and replaces a local path with `<local-path>`. An ambiguous or malformed credential-bearing remote can instead be the placeholder `***` or an unusable redacted string such as `***@github.com:`. The form does not open for a missing remote or for any listed value that is not still a Git remote, and it tells the operator to register from a terminal on the target. `POST /api/workspaces` refuses that same unusable remote as `invalid_input` rather than `origin_mismatch`. A credential-free remote, and a redacted URL that is still a Git remote, are unchanged. The dashboard then sends:

1. `POST /api/on-id/<target-machine-id>/workspaces` with `dry_run`, and shows what it will write.
2. The same request without `dry_run`, on the operator's confirmation.
3. `GET /api/on-id/<target-machine-id>/workspaces/<id>/replica-readiness`, and shows the report after the confirmed registration. Every request of the registration sequence is addressed by machine ID, as Start is, so a row drawn or a registration confirmed before its alias moved checks, registers on and reads the machine it displays, and another host's readiness or pull selector never reaches the pane [ORB-30720]. A typed refusal from that read — `not_replica_checkout`, `unknown_workspace` or `workspace_unavailable` — shows its reason in place of the report and withholds step 4 entirely, because the target's own start would refuse the same workspace. A route-missing 404 (the legacy fallback) or a transient read failure shows the error and keeps step 4 on a non-conflicting row. The registration's receipt shows in every case [ORB-30726]. A fresh open of the same still-unreported cell after submitting shows that receipt under **Register here** without the terminal command and without a new registration, even on a now-conflicting row. The receipt stays through delayed reporting, a repeated Not here and a conflicting owner claim. It is retired only once the target has been seen as a replica — including a replica report that arrived while the target was marked offline — and a later answering probe with the mark cleared shows it without the workspace; the cell then offers a fresh registration and the old readiness and Start are withdrawn [ORB-30903][ORB-30963]. A replica report followed by that absence while the readiness read is still pending marks the registration lost; it retires the moment its receipt settles, without another probe, so the older readiness reply never replaces the fresh registration, and a later replica report clears the mark [ORB-30962]. An offline or unreachable result without such a report keeps the receipt. A reading taken while the target was marked offline is never reused as an answer once the mark clears: a refresh that clears the mark but whose full probe fails leaves the target unknown, so the receipt stays until a probe succeeds [ORB-31000]. A pull start that is still in flight, has an unknown outcome, or has been accepted with or without a run id is kept through that retirement, because removing a workspace keeps its local state and does not prove the submission failed. A pending start remains disabled. The re-registered cell shows the outcome-unknown notice and run-history check for an unknown outcome or for an accepted receipt missing a run id, and the live run receipt for an accepted receipt with a run id. For an accepted receipt with a known run id, a failed run-status read leaves the receipt in place and Start withheld while the control is visible and polling continues. Start returns when a terminal run status is read, subject to the existing readiness, conflict and authorization rules. For an unknown outcome or a missing run id, Start returns after the operator acknowledges checking run history [ORB-30961]. If registration succeeds but Fleet reports an ownership conflict, the receipt and readiness result remain visible while the conflict withholds step 4. After the owner claim is resolved and Fleet no longer marks the row as conflicting, the pull controls return unless readiness has a typed refusal. An existing-replica cell separately reads readiness with `GET /api/on-id/<target-machine-id>/workspaces/<id>/replica-readiness`; that read is addressed by machine ID, matching its Start route, so a row drawn before its alias moved reads the machine it displays [ORB-30697].
4. Shows `orbit run auto --pull <owner>/<workspace> --for 1h` with instructions to run it from the replica checkout on that host, and a Start control. The checkout selects the replica without an ambiguous name-or-ID selector. Start sends `POST /api/on-id/<target-machine-id>/workflows/auto?workspace=<id>` with `pull` and a one-hour `for_duration`, as the Tasks dock does, and links the run it returns. The ID-only forward refuses a removed target rather than resolving its ID as another host's name. A refusal shows the owner's reason. Registration starts nothing, and Start is disabled with the reason for a session without the operator capability. A replica cell shows the same step under its readiness report and applies the same rule when its read fails: a typed refusal withholds the pull command and Start, while a route-missing 404 or a transient read failure keeps them below the error on a non-conflicting row. For a Conflict row, a successful readiness read or non-withheld error shows a note to resolve the owner claim in place of step 4; a typed readiness refusal shows its reason and retains that note. Neither case shows the pull command or Start until the conflict clears; then the pull controls return unless readiness has a typed refusal.

When the target is the serving host itself, the same requests go to the local router with no tunnel, as the forward already does.

## 5. The owner's host entry

A replica pulls from its owner over SSH, so it needs its own host entry for the owner. The forward refuses every `hosts…` path: host-file management stays on the serving host. Without an exception the flow would end at "now open a terminal on the target and run `orbit host add`".

This design makes one narrow exception, inside the register operation only ([decisions](4_decisions.md#the-register-action-may-add-the-owners-host-entry)):

- **Add only.** When the target has no entry for the owner and the request carries `owner_ssh`, the operation runs the existing `orbit host add` operation on the target. It never renames or removes an entry, and the forward's refusal of `hosts…` paths is unchanged.
- **Only the owner.** `host add` probes the SSH target and learns its `machine_id`. The operation keeps the entry only when that id equals the request's `owner`. Any other answer is refused and nothing is written.
- **It proves the path the replica will use.** The probe runs from the target with the target's SSH identity, which is the connection a pull drain needs.
- **Without `owner_ssh`,** the registration still succeeds, and the readiness report's `owner-host` row fails with the command to run.

## 6. Credentials and what runs on another host

- **No command is sent over SSH.** The serving dashboard sends HTTP requests to the target's own dashboard through the forward's tunnel. The target's Orbit decides what each request does.
- **What can be written on the target:** the registry rows, coordination binding and `.orbit/` seed of one named checkout; at most one `.gitignore` line in it; at most one host entry, for the owner. In step 4, one pull drain start, which the dashboard can already send. Nothing else, and no path outside the named checkout.
- **No credential is created, copied or stored.** The tunnel uses the serving host's SSH identity in batch mode, so a host that needs a prompt is unreachable and is reported as such. The owner probe uses the target's SSH identity. Orbit writes no key, no `authorized_keys` line and no SSH config.
- **The flow reports and never repairs** what is the operator's: SSH access, the Orbit binary and its version on the target, provider logins, and the scheduler unit. Each appears as a failing row with its command, as far as a check exists today.

## 7. Authority and audit

- **The operator session, nothing less.** Registering is a new governed dashboard operation, `workspace.register`, allowed to the operator capability only. A dashboard served without `--operator` answers 403 before reading the body, and the view shows the form read-only.
- **Two gates on a forwarded registration.** The serving dashboard requires `host.forward` before any SSH process starts. The target requires `workspace.register` on its own session, which has the operator capability only when the forward spawned it for an operator session.
- **Audited where the write happens.** The route runs the operation through the app execution path, which writes a `dashboard.operations` row on the target. A refused request is recorded as denied. The row names the caller the serving dashboard forwarded, the workspace, the checkout path, the owner, and whether a host entry was added.
- **The host entry is part of that record.** Dashboard host add, rename and remove each write a `dashboard.operations` row of their own [ORB-30345]. The entry this flow adds is recorded in the registration's row.
- **Starting the drain is its own governed operation,** as it is today, with its own record.

## 8. Build order and verification

Each step lands alone and is useful without the next.

1. **Membership view — done** [ORB-30349]. The table, the conflict mark, and the command in `not registered` cells.
2. **Readiness report — done** [ORB-30350]. The operation, the route, `orbit workspace readiness`, and the report in replica cells.
3. **Register action — done** [ORB-30351]. The operation moved into `orbit-core`, the route with `dry_run`, the governed operation and its audit row, the owner host entry, and the form. Route fields, codes and the audit row: [host commands](../host-registry/specs/host-commands.md#replica-registration-and-the-owners-host-entry).
4. **Start pulling — done** [ORB-30352]. The form's last step shows the `orbit run auto --pull <owner>/<workspace> --for 1h` command [ORB-30627, ORB-30684], with instructions to run it from the replica checkout on that host, and a Start control that sends the existing pull start to the target, addressed by the target's machine ID rather than its mutable name, so a renamed or reassigned alias cannot send the drain to another host and a removed machine is refused [ORB-30621]. A lost response or a 5xx (including the forward's 502 timeout) is an unknown outcome, not a failure: the control says the target may have started the pull, links its run history, and offers Start again only after the operator confirms they checked, because the start has no request identity to replay [ORB-30622]. A 4xx refusal such as `start_refused` shows its reason and keeps Start available. A replica cell that cannot read its readiness report keeps the command and Start for a route-missing 404 or a transient read failure, and withholds both for a typed refusal that the target's own start would repeat: `not_replica_checkout`, `unknown_workspace` and `workspace_unavailable` [ORB-30662]. The readiness read after registering follows the same rule: the registration shows, and a typed refusal there withholds both [ORB-30726]. An accepted start's receipt also shows the start's `warning` and `note` lines, through the same `submissionNoticeLines` projection the Tasks dock's drain feedback uses, so the first pull's validation-gate drift warning and its remedy are not lost. Fleet puts those lines, one per line, in a single info hint beside the started and settled receipt; the dock joins them with newlines into one feedback message; a receipt without them has no hint and shows the run and its link only [ORB-30626, ORB-30680]. An accepted start reads its run through the forward, when its disclosure opens or re-renders and every 15 seconds while the control is visible. Closing the disclosure or leaving Fleet pauses reads; reopening refreshes the same receipt immediately. Once the run is no longer pending, running or retrying (success, failed, timeout, cancelled, interrupted or held), the control keeps the result as a receipt ("Last run ... ended. It is no longer pulling.") and Start returns in the same tab, with no reload; a run that cannot be read leaves the control as it was. While a start is pending its button is disabled and a second click is ignored.

Verification:

- **Parity.** `orbit workspace init --role replica` writes the same registry rows, binding and `.orbit/` content before and after the move, and its JSON is unchanged.
- **Refusals write nothing.** A wrong path, a mismatched remote, an owner equal to this host, a registered path with different values, and a non-operator session each leave the registry and the host file untouched.
- **The host entry.** An `owner_ssh` that answers with another `machine_id` adds no entry.
- **Readiness rows.** Each row's state equals the state of the check it names, for a passing and a failing case.
- **Existing-replica readiness by machine ID (manual Fleet QA).** Use a serving dashboard that lists two hosts, A and B, with a replica row for workspace W displayed as A. Rename A and give its old alias to B, then do not reload the Fleet view: the row still shows A. Open the existing-replica row's `replica` cell and confirm, in the network panel, that its readiness read goes to `/api/on-id/<A's machine ID>/workspaces/W/replica-readiness` and shows A's report, so the pull command and Start stay when A still registers W and is healthy. B's answer (`unknown_workspace` or `workspace_unavailable`) must not hide them. Then make W refuse on A itself (for example, move A's replica checkout away), reopen the cell, and confirm the typed refusal still withholds the command and Start. Do not press Start during either check, and send no pull to B. No automated test covers the cell's read path, because dashboard JavaScript has no automated test layer; this check is its verification.
- **Registration readiness by machine ID (manual Fleet QA).** Use a serving dashboard that lists two hosts, A and B, with an unregistered cell for workspace W displayed as A. Open its drawer, check and confirm the registration, and while the confirmation is in flight (hold its response with a controlled host or proxy) rename A and give its old alias to B. Confirm in the network panel that the check, the registration and the readiness read all go to `/api/on-id/<A's machine ID>/workspaces…`, and that the pane shows A's report or A's refusal. A typed refusal (`unknown_workspace`, `workspace_unavailable` or `not_replica_checkout`) shows with no pull command and no Start. B's `unknown_workspace` or its pull selector must not appear. Do not press Start, and send no pull to B. No automated test covers the form, because dashboard JavaScript has no automated test layer; this check is its verification.
- **Audit.** An accepted and a denied registration each write one row on the target.

## 9. Concerns & Honest Limitations

- **The operator session's reach grows.** The forward already lets an operator session act as operator on every host the serving host's SSH identity can reach. That now includes registering a checkout and adding one host entry there.
- **The view is the serving host's view.** It shows the hosts in this host's host file. A replica on a host this one has not registered is invisible, and an owner still keeps no list of its replicas.
- **Orbit must already be installed and reachable.** A new machine still needs Orbit, SSH access and provider logins set up by hand before the flow can start.
- **The checkout must already exist.** The flow clones nothing. The one onboarding this design is drawn from had a checkout in place; a clone would need the target's git credentials and a decision on where repositories live.
- **The path is typed by the operator.** The remote check catches a wrong repository, not a second checkout of the right one, such as a worktree.
- **It registers and does not undo.** Removing a replica, re-pointing it at another owner, and anything needing `--force` stay with the command line.
- **A missing provider login shows late.** Doctor's `provider-auth` probe emits only warning rows for active pull-drain exclusions (or inspection errors) and returns nothing otherwise, so the `providers` row reports `skipped` whenever no active pull drain excludes an account — before, during, and after healthy drains — and never reports `pass`.
- **Readiness is not correctness.** A replica can pass every row and still build differently from the owner, with another compiler version for instance. The `pull` row sees drift in the two validation command lists, and in the `pr.*` settings the owner decides, and nothing below them. Each claim captures both from the owner. A drain record from an older build can lack the owner's `pr.*` settings, and the row then does not compare them.
- **The scheduler unit is not installed by the flow.** It is a system change on the target, shown as a row with its command.

## Task References

- [ORB-30319] — Designed host onboarding from the dashboard.
- [ORB-30349] — Builds step 1, the membership view.
- [ORB-30350] — Builds step 2, the replica readiness report.
- [ORB-30351] — Builds step 3, the register action.
- [ORB-30352] — Builds step 4, the control that starts pulling.
- [ORB-30345] — Added the audit row to dashboard host edits.
- [ORB-30787] — Redesigned Fleet into tabs and a membership view that scales to many hosts, with suggestions.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
