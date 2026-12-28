---
title: Plugin Pages — Overview
id: DS-70
owner: claude
created_date: 2026-11-27
updated_date: 2026-12-23
last_validated: 2026-12-09
status: Accepted
stage: shipped
next: "—"
feature: plugin-pages
doc_role: overview
type: design
summary: "A plugin ships a static web bundle that the dashboard serves in a sandboxed frame as a sub-tab under Plugins, reading data only through the plugin's own tools"
tags: [plugin-pages, plugins, dashboard, orbit-web]
related_features: [plugins, user-interface, remote-access]
related_artifacts: [ORB-29504]
---

# Plugin Pages — Overview

A plugin page is a screen a plugin ships and the dashboard shows as a sub-tab under Plugins. The
plugin supplies built static files. The dashboard writes them into one document and shows it
in a sandboxed frame, and the page gets data only by calling tools the plugin's manifest names.
It exists so that a plugin such as Scribe or Formation can show the operator more than a table,
without plugin code ever running
with the dashboard's authority. The operator approved the design on 2026-11-27
([ORB-29504]). The manifest key, its validation, the bundle digest and the listings are
built ([ORB-29534]). The server writes an active page as one document under its frame policy
and runs the read-only tool calls it declares ([ORB-29536]), and the dashboard renders enabled
pages as sub-tabs under Plugins inside the sandboxed frame with its bridge relay ([ORB-29537]).
A page runs one of its plugin's mutating tools only as an action the operator consented to
at enable and confirms in a dialog the dashboard draws outside the frame ([ORB-29539]).
With another host selected, this dashboard writes that host's page from the parts its parts
route returns, under its own policy ([ORB-29538]).

## 1. Motivation

The [plugin standard](../plugins/1_overview.md) gives a plugin one manifest, one sandboxed backend,
consented grants and audited tool calls. Before pages, its dashboard contribution was
declarative: panels drawn by one generic renderer and link tiles ([ORB-12738]). A plugin had
no dashboard screen for data that did not fit a panel.

At design time:

| Observed | Cause |
|---|---|
| Formation's roster view, mail log and status designs each end with a pane or a page to be built later, and have nowhere to put one. Scribe has no view outside the terminal | A panel is `kv`, `table`, `markdown` or `json` over one read-only tool. It cannot draw a tree, group a thread or lay out several reads on one screen |
| A panel cannot be filtered. A mail log shows its default fifty rows and nothing else | The panel read passes the tool no input |
| A plugin that wants its own screen links to a server it hosts itself | The link tile opens another port in a new browser tab. That port is not carried by `orbit web connect` or by the host picker, so the screen is missing wherever the dashboard is reached from another machine |
| The Plugins tab is one list | The standard says plugins cannot add tabs, and `router.js` has one `plugins` entry |

The standard excluded dashboard code on purpose: script from a plugin would run with the
dashboard's origin and could call every `/api/*` route the operator's session can. That
reason holds, and the design keeps it.

**Goal.** A plugin ships a page, and the operator opens it as a sub-tab under Plugins, on the local host
or any host the dashboard reaches. The page draws whatever it wants and gets its data only by
calling tools its own manifest names, through the same audited dispatch as every other tool
call. Orbit runs no new process and needs no new runtime to serve it. Panels, links and the
rest of the plugin standard are unchanged, and plugins still add no top-level destination.

**Not in it:**

- **Top-level destinations.** Pages live under Plugins. The rail's ten destinations stay
  Orbit's.
- **Changing what a panel is.** Panels keep one renderer and no input. A plugin whose data fits
  a table should still use one, since it costs no bundle.
- **Building pages.** No install-time build for a bundle and no dependency fetch. The consented
  build the standard has is for the backend.
- **The Scribe and Formation pages themselves.** Each needs a plugin manifest, read-only tools
  over its CLI's JSON, and a bundle, designed in its own repository.
- **Pages for task or run detail.** A plugin does not add sections to Orbit's own screens.

## 2. Core Concepts

| Term | Meaning |
|---|---|
| Page | One entry under `spec.web.pages` in a plugin's manifest: an id, a title, a directory and the tools it may call |
| Bundle | The page's built static files: `index.html` for the markup, and the scripts and styles the manifest lists. Its digest is recorded at install |
| Frame | The sandboxed frame the dashboard draws the page in. It has a unique origin and no network, and it fetches nothing after its own document |
| Bridge | The `postMessage` exchange by which a page asks the dashboard to call one of its declared tools |
| Action | A page's request to run one of its plugin's mutating tools, run only after the operator confirms it in a dialog the dashboard draws |
| Kit | A script and a stylesheet Orbit serves, which wrap the bridge and carry the dashboard's look |

## 3. At a Glance

The table maps each concern to the design section that owns it and the phase that delivers
it. Phases 1, 2 and 3 are built.

| Concern | Design section | Phase |
|---|---|---|
| What a plugin declares, and what validation refuses | [The manifest](./2_design.md#1-the-manifest) | 1, done by [ORB-29534] |
| How the page is served, and what the frame cannot do | [Serving](./2_design.md#2-serving) | 1, done by [ORB-29536] |
| How a page gets data | [The bridge](./2_design.md#3-the-bridge) | 1, done by [ORB-29536] and [ORB-29537] |
| Where the operator finds a page | [Surfaces](./2_design.md#4-surfaces) | 1, done by [ORB-29537] |
| Pages of a host reached through this dashboard | [Other hosts](./2_design.md#5-other-hosts) | 2, done by [ORB-29538] |
| Why Orbit starts no server for a page | [Why no server per plugin](./2_design.md#6-why-no-server-per-plugin) | — |
| A page that changes something | [The bridge](./2_design.md#3-the-bridge) | 3, done by [ORB-29539] |
| The Scribe and Formation pages | [Phasing](./2_design.md#8-phasing) | 4 |

## 4. Decided at approval

The operator approved the design as drafted on 2026-11-27. Two points were open questions in
the draft and were approved with the recommendation. Both are recorded in the
[decisions](./4_decisions.md):

1. **A page is a static bundle; Orbit starts no server for it.** A page gets server-side work
   only through its plugin's tools.
2. **Pages read first; actions come later, behind a confirmation the dashboard draws.**

The page contract was then measured in browsers and did not hold ([ORB-29532]). The operator
approved its replacement on 2026-11-27 ([ORB-29573]), recorded as a third decision:

3. **A page is one document, and its frame fetches nothing.** Orbit writes it from the
   plugin's files and admits each script by hash; the origin guard is unchanged.

## 5. Build

| Phase | Task |
|---|---|
| 1. Local read-only pages | Done: [ORB-29532] measured the frame policy; [ORB-29573] revised the contract; [ORB-29534] added the manifest, validation and digest; [ORB-29536] served pages and calls; [ORB-29537] added the frame and relay |
| 2. Pages on other hosts | Done: [ORB-29538] built forwarding |
| 3. Actions | Done: [ORB-29539] built confirmed actions |
| 4. First pages | Outside Orbit scope; designed in the Formation and Scribe repositories |

## Task References

- [ORB-12738] — added the Plugins tab, the generic panel renderer and link tiles.
- [ORB-29504] — designed plugin pages, approved by the operator.
- [ORB-29532] — measures the frame policy in browser engines.
- [ORB-29534] — adds `spec.web.pages`, validation, the bundle digest and the listings.
- [ORB-29536] — serves a page under the frame policy and runs its tool calls.
- [ORB-29537] — adds the Plugins sub-tabs, the page frame and the bridge relay.
- [ORB-29538] — showed another host's pages through the forwarder, written here from their parts.
- [ORB-29539] — added actions behind consent and a dashboard-drawn confirmation.
- [ORB-29573] — revised the page contract to one document after the engine measurement.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
