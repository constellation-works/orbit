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

These mutation tools require operator capability; agent sessions are refused.
Pass a JSON object as the tool input. `id` accepts the experiment ID or name
shown by `orbit.experiment.list`; each supplied reason is recorded in the event
log.

| Tool | Input | Effect |
|---|---|---|
| `orbit.experiment.pause` | `{"id":"<ID-or-name>","reason":"<reason>"}` | Pause a running experiment and stop new enrollment. Tasks already assigned keep their arm. |
| `orbit.experiment.resume` | `{"id":"<ID-or-name>"}`; optional `reason` | Resume a paused experiment and allow enrollment again. Refused while 3 other experiments are running. |
| `orbit.experiment.abandon` | `{"id":"<ID-or-name>","reason":"<reason>"}` | End a draft, running or paused experiment without a conclusion and stop enrollment. Fresh admissions receive no overlay; runs and claims already admitted keep their captured treatment. |

Inspect the state and ordered event log with
`orbit.experiment.show` and input `{"id":"<ID-or-name>"}`. Inspect arm
outcomes, intervals, differences and verdict with `orbit.experiment.readout`
and the same `id` input; optional `metric` narrows the report while the
verdict still uses the primary metric and guardrails.

Arm assignments and exclusions are sticky and enrollment stays historical.
Concluded and abandoned experiments apply no treatment to a fresh admission.
Owner runs and claim receipts keep their frozen treatment on resume. For a
fresh crew admission, an explicit run choice or a later audited task pin wins;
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
own memory. Memory has no switch or command of its own: it is stored and
delivered only while a running experiment has a memory arm, and pausing or
concluding stops it. In `shadow` the owner records the capture and delivers
nothing; in `live` the assigned arm delivers it.

Verify with `orbit experiment list [--status <status>]`,
`orbit experiment show <id-or-name>` (arms and event log) and
`orbit experiment readout <id-or-name> [--metric <name>]` (per-arm outcomes
and intervals throughout, computed from recorded assignments and work records;
verdict `collecting` until the horizon, `withheld` when a sample-ratio or
treatment-delivery check fails). The dashboard's **Analytics › Experiments**
page lists experiments with per-arm enrollment and readouts; a slow or failed
readout holds only the **Result** and **Trust** tabs (own loading or error
state with a Retry), while the header and **Setup** tab stay available.
