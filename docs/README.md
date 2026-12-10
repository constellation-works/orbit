---
type: context
summary: Start page for the Orbit docs, with three doors by reader and a map from each subject to its pages.
last_validated: 2026-12-10
---

# Orbit docs

Use this page to find the one doc you need, by who you are and by subject.

- **New to Orbit:** start with the [getting-started pages](https://orbit-cli.com/getting-started/) on orbit-cli.com.
- **Running Orbit:** look up a setting in the [configuration reference](config/README.md), or fix a failure with the [runbooks](INDEX.md#runbooks).
- **Changing Orbit:** read [Developing Orbit](DEVELOPMENT.md).

| Subject | Learn | Set up | Fix | Why |
|---|---|---|---|---|
| Tasks: units of work an agent delivers | [Task lifecycle](https://orbit-cli.com/concepts/tasks/) | [Workflow defaults](config/03-workflow.md), [Task tags](config/04-workflow-tags.md) | [Stuck and held runs](runbooks/RB-18-stuck-job-runs.md) | [Operator admission](principles/05-operator-admission.md), [Pilot first](principles/06-pilot-before-promote.md) |
| Crews: a provider and model that run a task | [Crews](https://orbit-cli.com/concepts/agents/#crews) | [Crew selection](config/06-crews.md) | — | — |
| Drains: timed runs that work through the backlog | [Delivery window](https://orbit-cli.com/how-to/continuous-delivery/) | [Drain keeper](config/03-workflow.md#workflowstanding_drain--the-opt-in-drain-keeper) | [Stuck and held runs](runbooks/RB-18-stuck-job-runs.md) | [Standing drain](design/standing-drain/1_overview.md) |
| Review: an independent check of each change | [Review layers](https://orbit-cli.com/concepts/tasks/#review-layers) | [Review settings](config/11-review.md) | [Review gate](runbooks/RB-16-review-gate.md) | [Review gate design](design/review-gate/1_overview.md) |
| Sandbox: the OS limits on an agent's run | [Platform support](https://orbit-cli.com/concepts/agents/#platform-support) | [Sandbox settings](config/09-sandbox.md) | [Sandbox probe fails](runbooks/RB-11-linux-sandbox.md#if-the-probe-still-fails) | [Policy and sandbox](design/policy-sandbox/1_overview.md) |
| Dashboard: Orbit's web interface | [Use the dashboard](https://orbit-cli.com/how-to/dashboard/) | [Dashboard access](config/02-machine.md#dashboard-over-tailscale-serve) | [Dashboard health](runbooks/RB-10-health-checks.md#probe-dashboard-health) | [User interface](design/user-interface/1_overview.md) |
| Hosts: machines Orbit runs on | [Run across hosts](https://orbit-cli.com/how-to/multi-host/) | [Machine settings](config/02-machine.md) | [Host under pressure](runbooks/RB-07-distributed-drain.md#host-resource-pressure) | [Host registry](design/host-registry/1_overview.md), [Distributed drain](design/distributed-drain/1_overview.md) |
| Plugins: add-ons that extend Orbit | [Install plugins](https://orbit-cli.com/how-to/plugins/) | [Plugin settings](config/14-extensions.md#plugins--orbitpluginsyaml-and-pluginsns) | — | [Plugins design](design/plugins/1_overview.md) |
| Scheduled work: routines and auto-tasks that start on a clock | [Routines and auto-tasks](https://orbit-cli.com/concepts/scheduling/) | — | [Host clock](runbooks/RB-10-health-checks.md#check-the-host-clock) | [Routines](design/routines/1_overview.md), [Auto-tasks](design/auto-tasks/1_overview.md) |
| State and backups: where Orbit keeps its data | [Back up state](https://orbit-cli.com/how-to/state-and-backup/) | — | [Recover database](runbooks/RB-06-database-recovery.md), [Protect state](runbooks/RB-17-state-and-backup.md) | — |

Every doc, by kind, is in the [full list](INDEX.md).
