---
type: context
summary: Start page for Orbit docs, with reader doors, a subject map and a separate Why map for maintainers and agents.
last_validated: 2026-12-10
created_date: 2026-12-09
---

# Orbit docs

Use this page to find a repository guide by subject. The [Orbit documentation website](https://orbit-cli.com/) has the user-facing documentation; start with its [getting-started pages](https://orbit-cli.com/getting-started/) for an introduction.

- **New to Orbit:** start with the [getting-started pages](https://orbit-cli.com/getting-started/).
- **Running Orbit:** browse the [configuration guide](config/README.md) or find a procedure in the [runbooks](runbooks/README.md).
- **Changing Orbit:** read [Developing Orbit](DEVELOPMENT.md).

| Subject | Learn | Set up | Fix |
|---|---|---|---|
| Configuration: Orbit's settings | [Configuration guide](config/README.md) | [Settings index](CONFIG.md) | — |
| Operations: procedures for running Orbit | [Runbooks by subject](runbooks/README.md) | — | — |
| Contributor workflow | [Developing Orbit](DEVELOPMENT.md) | — | — |
| Tasks: units of work an agent delivers | [Task lifecycle](https://orbit-cli.com/concepts/tasks/) | [Workflow defaults](config/03-workflow.md), [Task tags](config/04-workflow-tags.md) | [Stuck and held runs](runbooks/RB-18-stuck-job-runs.md) |
| Crews: a provider and model that run a task | [Crews](https://orbit-cli.com/concepts/agents/#crews) | [Crew selection](config/06-crews.md) | — |
| Drains: timed runs that work through the backlog | [Delivery window](https://orbit-cli.com/how-to/continuous-delivery/) | [Drain keeper](config/22-workflow-concurrency.md#let-the-clock-start-drains) | [Stuck and held runs](runbooks/RB-18-stuck-job-runs.md) |
| Review: an independent check of each change | [Review layers](https://orbit-cli.com/concepts/tasks/#review-layers) | [Review settings](config/11-review.md) | [Review gate](runbooks/RB-16-review-gate.md) |
| Sandbox: the OS limits on an agent's run | [Platform support](https://orbit-cli.com/concepts/agents/#platform-support) | [Sandbox settings](config/09-sandbox.md) | [Sandbox probe fails](runbooks/RB-11-linux-sandbox.md#if-the-probe-still-fails) |
| Dashboard: Orbit's web interface | [Use the dashboard](https://orbit-cli.com/how-to/dashboard/) | [Dashboard access](config/02-machine.md#dashboard-over-tailscale-serve) | [Dashboard health](runbooks/RB-10-health-checks.md#probe-dashboard-health) |
| Hosts: machines Orbit runs on | [Run across hosts](https://orbit-cli.com/how-to/multi-host/) | [Machine settings](config/02-machine.md) | [Host under pressure](runbooks/RB-42-host-shutdown-and-pressure.md#host-resource-pressure) |
| Plugins: add-ons that extend Orbit | [Install plugins](https://orbit-cli.com/how-to/plugins/) | [Plugin settings](config/14-extensions.md#plugins--orbitpluginsyaml-and-pluginsns) | — |
| Scheduled work: routines and auto-tasks that start on a clock | [Routines and auto-tasks](https://orbit-cli.com/concepts/scheduling/) | [Host-health check](config/29-host-health.md) | [Host clock](runbooks/RB-10-health-checks.md#check-the-host-clock) |
| State and backups: where Orbit keeps its data | [Back up state](https://orbit-cli.com/how-to/state-and-backup/) | — | [Recover database](runbooks/RB-06-database-recovery.md), [Protect state](runbooks/RB-17-state-and-backup.md) |
| Code structure: where Orbit's responsibilities live | [Architecture map](architecture/README.md) | — | — |
| Reusable implementation patterns | [Design patterns](design-patterns/README.md) | — | — |

## For maintainers and agents: Why Orbit works this way

The Why column links the design documents and principles behind each subject. The [full documentation index](INDEX.md) lists every guide and record.

| Subject | Why |
|---|---|
| Tasks | [Operator admission](principles/05-operator-admission.md), [Pilot first](principles/06-pilot-before-promote.md) |
| Drains | [Standing drain](design/standing-drain/1_overview.md) |
| Review | [Review gate design](design/review-gate/1_overview.md) |
| Sandbox | [Policy and sandbox](design/policy-sandbox/1_overview.md) |
| Dashboard | [User interface](design/user-interface/1_overview.md) |
| Hosts | [Host registry](design/host-registry/1_overview.md), [Distributed drain](design/distributed-drain/1_overview.md) |
| Plugins | [Plugins design](design/plugins/1_overview.md) |
| Scheduled work | [Routines](design/routines/1_overview.md), [Auto-tasks](design/auto-tasks/1_overview.md) |
