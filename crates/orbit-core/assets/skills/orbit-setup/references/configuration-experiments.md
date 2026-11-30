# Configuration: experiments

## Contents

- [Experiments](#experiments)

## Experiments

Experiments compare a control arm with treatments that vary instructions,
skills, tools, crew, an allowlisted config value, or agent memory (a memory
arm). `[experiments]` is workspace policy:

| Key | Default | Bound or effect |
|---|---|---|
| `experiments.enabled` | `false` | Boolean switch that permits experiments to start. |
| `experiments.config_keys` | `[]` | Advanced list of config keys an experiment may override. Empty allows no config overlays. |

Add or merge it in `<workspace>/.orbit/config.toml`:

```toml
[experiments]
enabled = true
```

At most 3 experiments run at once per workspace; a readout withholds its
verdict when any treatment arm's delivered rate is below 0.9.
`experiments.max_running` and `experiments.min_delivered_rate` load with a
deprecation warning, are ignored, and stop being recognised after 2026-12-08.

An overlay key needs both the built-in typed allowlist and
`experiments.config_keys`; any other key, a wrong-typed value, or an
out-of-bounds number is refused at experiment start. The allowlist holds
exactly two keys, both without effect today and kept so historical
experiments load:

- `workflow.explore.max_calls_per_run`, an integer from `1` to `100`,
  ignored since explorer removal.
- `visual_review.reviewer`, a boolean, ignored since visual review was
  removed.

List only the keys the arms override. Read it back with
`orbit config get experiments.config_keys`; `orbit config show --all` shows
effective values with source, `orbit config get <key>` one value.

Operator commands (required arguments shown; `--help` lists options; `<ID>` is
the experiment's ID or name):

| Command | Use it when | Verify with |
|---|---|---|
| `orbit experiment create [OPTIONS] <NAME>` | Define a new draft. Options include `--hypothesis`, `--arms`, `--population`, `--primary-metric`, `--guardrails`, `--min-sample`, `--max-days` and `--mode`. | `orbit experiment show <ID>` |
| `orbit experiment update [OPTIONS] <ID>` | Change a draft's definition before starting it. | `orbit experiment show <ID>` |
| `orbit experiment clone [OPTIONS] --name <NAME> <ID>` | Copy a definition into a new named draft. | `orbit experiment show <NAME>` |
| `orbit experiment start [OPTIONS] <ID>` | Start a ready draft, opening its first segment and freezing its definition. | `orbit experiment show <ID>` |
| `orbit experiment pause [OPTIONS] --reason <REASON> <ID>` | Stop enrollment temporarily. | `orbit experiment show <ID>` |
| `orbit experiment resume [OPTIONS] <ID>` | Resume a paused experiment. | `orbit experiment show <ID>` |
| `orbit experiment reweight [OPTIONS] --reason <REASON> <ID>` | Change arm weights or retire arms in a running or paused experiment, opening a new segment. Supply `--weights <WEIGHTS>` and/or repeat `--retire <RETIRE>`. | `orbit experiment show <ID>` |
| `orbit experiment assign [OPTIONS] --task <TASK_ID> --arm <ARM> <ID>` | Force a nonterminal task into an active arm of a running shadow or live experiment, when it has no assignment there or only an `explicit_crew` exclusion. | `orbit experiment show <ID>` |
| `orbit experiment conclude [OPTIONS] --reason <REASON> <ID>` | Finish and record the chosen arm with `--arm <ARM>`, or omit `--arm` to record none. | `orbit experiment readout <ID>` |
| `orbit experiment abandon [OPTIONS] --reason <REASON> <ID>` | End without recording a conclusion. | `orbit experiment show <ID>` |
| `orbit experiment delete [OPTIONS] --reason <REASON> <ID>` | Remove a finished experiment that never applied a treatment. | `orbit experiment list` (confirm it is absent) |

### Operator MCP lifecycle tools

The default operator profile does not advertise the `experiments` toolset.
Enable it on the operator's own server entry with `--operator` (the operator
capability) and `--toolset`:

```json
{
  "mcpServers": {
    "orbit": {
      "command": "orbit",
      "args": ["mcp", "serve", "--operator", "--toolset", "experiments"]
    }
  }
}
```

For a federated server, use `["mcp", "serve", "--mode", "federated",
"--operator", "--toolset", "experiments"]`. Do not add `--operator` to a server
an agent launches. `--toolset` replaces `machine.mcp.toolsets` for that server,
so list every opt-in toolset it needs. Restart the MCP connection after editing
the entry: an open session keeps its starting toolset.

MCP clients list each tool under its advertised name: the canonical
`orbit.experiment.<verb>` with dots replaced by underscores, so
`orbit.experiment.pause` is `orbit_experiment_pause`. Use the advertised names
below. `orbit_experiment_delete` is not advertised; use
`orbit experiment delete` on the CLI.

These mutation tools require operator capability; agent sessions are refused.
Pass a JSON object as the tool input. `id` accepts the experiment ID or name
shown by `orbit_experiment_list`; each supplied reason is recorded in the event
log. Every tool takes the `workspace` selector described below.

| Tool | Input | Effect |
|---|---|---|
| `orbit_experiment_pause` | `{"workspace":"<selector>","id":"<ID-or-name>","reason":"<reason>"}` | Pause a running experiment and stop new enrollment. Tasks already assigned keep their arm. |
| `orbit_experiment_resume` | `{"workspace":"<selector>","id":"<ID-or-name>"}`; optional `reason` | Resume a paused experiment and allow enrollment again. Refused while 3 other experiments are running. |
| `orbit_experiment_abandon` | `{"workspace":"<selector>","id":"<ID-or-name>","reason":"<reason>"}` | End a draft, running or paused experiment without a conclusion and stop enrollment. Fresh admissions receive no overlay from the abandoned experiment; other running experiments keep theirs. Runs and claims already admitted keep their captured treatment, except crew memory: it is delivered only while a running experiment has a memory arm, so abandoning the last such experiment stops memory on later owner and claimed dispatches. Existing revisions and captures stay stored. |

The other operator verbs use the same pattern (`orbit_experiment_create`,
`_update`, `_clone`, `_start`, `_reweight`, `_assign`, `_conclude`) and the same
`workspace` rule; their other inputs follow each tool's `tools/list` schema.

Inspect the state and ordered event log with `orbit_experiment_show` and input
`{"workspace":"<selector>","id":"<ID-or-name>"}`. Inspect arm outcomes,
intervals, differences and verdict with `orbit_experiment_readout` and the same
input; optional `metric` narrows the report while the verdict still uses the
primary metric and guardrails. List experiments with `orbit_experiment_list`
and `{"workspace":"<selector>"}`; optional `status` is one of `draft`,
`running`, `paused`, `concluded` or `abandoned`.

**Workspace.** Every MCP experiment tool is workspace-scoped. Whether a call
needs `workspace` depends on the route and the session's binding:

- **Local, bound:** the server can be started with `--workspace <selector>`;
  `orbit mcp init` writes that argument into the entry it generates for a
  workspace. A client can also announce `_meta.orbit.workspace` in its MCP
  `initialize` request to bind that session. If both are present, the announced
  selector takes precedence over the launch value. Omit `workspace` on a tool
  call to use the session binding, or pass a `workspace` selector on that call
  to override it. For example, an initialize request can announce
  `{"_meta":{"orbit":{"workspace":"ws_default"}}}`; a later
  `orbit_experiment_list` call with `{"workspace":"ws_override"}` uses
  `ws_override`.
- **Local, unbound:** if neither launch nor initialize supplies a workspace,
  pass `workspace` on each call, including `list`, `show` and `readout`. An
  experiment `id` does not select a workspace, because experiment IDs are
  workspace-local. Call `orbit_workspace_list` with `{}`; it is always
  advertised. Pass the workspace's logical `id` (`ws_…`) as `workspace`. A
  direct server also resolves a registered name or checkout path, but the ID
  avoids ambiguity.
- **Federated:** launch is unbound by default. Call `orbit_workspace_list` and
  copy its returned `selector` exactly into each call's `workspace`. The value
  is host-qualified, as `hm_…/ws_…`; for example,
  `{"workspace":"hm_…/ws_…"}`. A federated host can use a host-qualified
  workspace announced in initialize metadata as a runtime fallback when a raw
  tool request omits `workspace`. The advertised federated schema still
  requires the explicit selector, so clients should pass the discovered
  host-qualified value on each call. A bare name, a bare `ws_*` ID or a local
  path is refused as `unknown_selector`.

Arm assignments and exclusions are sticky and enrollment stays historical.
Concluded and abandoned experiments apply no treatment to a fresh admission.
Already-admitted owner runs and claim receipts keep their captured treatment on
resume. Crew memory remains subject to its dispatch-time gate: a captured block
from a live memory arm is sent only when the dispatch role and model match its
capture and any running experiment in the workspace, shadow or live, has a
memory arm. A different experiment may keep that workspace gate open. A claim
sends its captured block only after the owner confirms the gate is on; an off or
unavailable observation suppresses delivery without changing the capture. For
a fresh crew admission, an explicit run choice or a later audited task pin wins;
a force supersedes an older task pin (and wins an exact timestamp tie). A crew
override suppresses the whole crew-bearing arm and records the intended digest
and actual crew without rewriting enrollment.

Agent sessions may use only the read-only commands; the rest are
operator-only:

- `orbit experiment list`
- `orbit experiment show <id-or-name>`
- `orbit experiment readout <id-or-name>`

`shadow` records assignments without applying treatments; `live` applies the
arm's instructions, skills, tools, crew and allowlisted config values. A
memory overlay is `{"memory":{"roles":["implement"],"global":false}}`: `roles`
lists `implement`, `review` or `recovery` (default `implement`); `global`
(default false) adds the shared global space. Only one experiment per task may
own memory. Memory has no switch or command of its own. A running shadow or
live experiment with a memory arm enables new note writes and captures for
assigned tasks. Existing revisions and captured blocks remain stored when the
last such experiment stops; with the gate off, no new notes or memory captures
are produced and memory is omitted from dispatches. Delivery also requires a
matching live memory overlay for the dispatch role and model; claimed dispatches
send only the owner's captured block after owner confirmation. In `shadow` the
owner records the capture but delivers nothing; in `live` the assigned arm can
deliver it when the workspace, role and model gates pass.

Verify with `orbit experiment list [--status <status>]`,
`orbit experiment show <id-or-name>` (arms and event log) and
`orbit experiment readout <id-or-name> [--metric <name>]` (per-arm outcomes
and intervals throughout, computed from recorded assignments and work records;
verdict `collecting` until the horizon, `withheld` when a sample-ratio or
treatment-delivery check fails). The dashboard's **Analytics › Experiments**
page lists experiments with per-arm enrollment and readouts; a slow or failed
readout holds only the **Result** and **Trust** tabs (own loading or error
state with a Retry), while the header and **Setup** tab stay available.
