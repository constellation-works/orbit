---
type: context
summary: Orbit Configuration
last_validated: 2026-11-22
---

# Orbit Configuration

See the [configuration reference index](config/README.md#orbit-configuration) for all topics, or follow an original section heading below.

## [Environment variables](config/01-environment.md#environment-variables)

## [Resident evolution ledger](config/README.md#resident-evolution-ledger)

## [Where config lives](config/README.md#where-config-lives)

## [Host-health auto-task](config/09-sandbox.md#host-health-auto-task)

## [Inspecting and editing](config/README.md#inspecting-and-editing)

## [`[machine]` — who this machine is](config/02-machine.md#machine--who-this-machine-is)
### [Dashboard over Tailscale Serve](config/02-machine.md#dashboard-over-tailscale-serve)
### [MCP roles and toolsets](config/02-machine.md#mcp-roles-and-toolsets)
### [`[machine.auto_concurrency]` — host forecast admission](config/02-machine.md#machineauto_concurrency--host-forecast-admission)
### [Worker containment](config/02-machine.md#worker-containment)

## [`[workflow]` — branch and crew defaults](config/03-workflow.md#workflow--branch-and-crew-defaults)
### [Task types](config/03-workflow.md#task-types)
### [Unlocked context paths](config/03-workflow.md#unlocked-context-paths)
### [Footprint lock modes](config/03-workflow.md#footprint-lock-modes)
### [Revalidating an unlocked-path repair](config/05-workflow-validation.md#revalidating-an-unlocked-path-repair)
### [Light delivery: `skip-review` and `skip-validation`](config/04-workflow-tags.md#light-delivery-skip-review-and-skip-validation)
### [Landed diff classification](config/03-workflow.md#landed-diff-classification)
### [Regression layers](config/03-workflow.md#regression-layers)
### [Review-skip tags: `workflow.review_skip_tags`](config/04-workflow-tags.md#review-skip-tags-workflowreview_skip_tags)
### [Generated paths are regenerated, not merged](config/03-workflow.md#generated-paths-are-regenerated-not-merged)
### [What `orbit init` seeds](config/03-workflow.md#what-orbit-init-seeds)
### [`[workflow.resource_throttle]` — host pressure](config/03-workflow.md#workflowresource_throttle--host-pressure)
### [`[workflow.task_pilot_freshness]` — when a task is piloted again](config/03-workflow.md#workflowtask_pilot_freshness--when-a-task-is-piloted-again)
### [`[workflow.activity_timeouts]` — CLI agent wall-clock budgets](config/03-workflow.md#workflowactivity_timeouts--cli-agent-wall-clock-budgets)
### [`[workflow.mid_run_steering]` — operator comments after dispatch](config/03-workflow.md#workflowmid_run_steering--operator-comments-after-dispatch)
### [`[workflow.standing_drain]` — the opt-in drain keeper](config/03-workflow.md#workflowstanding_drain--the-opt-in-drain-keeper)
### [Task riskiness scores](config/03-workflow.md#task-riskiness-scores)
### [Retired explorer configuration](config/03-workflow.md#retired-explorer-configuration)
### [`[workflow.agent_corpus]` — activity-scoped workspace knowledge](config/03-workflow.md#workflowagent_corpus--activity-scoped-workspace-knowledge)
### [`[workflow.tag_instructions.<tag>]` — extra instructions for tagged tasks](config/04-workflow-tags.md#workflowtag_instructionstag--extra-instructions-for-tagged-tasks)
### [`[workflow.pilot_notes.<label>]` — per-task notes for the task pilot](config/04-workflow-tags.md#workflowpilot_noteslabel--per-task-notes-for-the-task-pilot)
### [`[workflow.validation_env]` — the toolchain required validation runs with](config/05-workflow-validation.md#workflowvalidation_env--the-toolchain-required-validation-runs-with)
#### [Workspace build output](config/05-workflow-validation.md#workspace-build-output)
#### [Incremental compilation](config/05-workflow-validation.md#incremental-compilation)
#### [Agent sessions share the configured PATH](config/05-workflow-validation.md#agent-sessions-share-the-configured-path)
#### [Required validation](config/05-workflow-validation.md#required-validation)
#### [Missing tools block the task](config/05-workflow-validation.md#missing-tools-block-the-task)
#### [Supervisor stops are inconclusive](config/05-workflow-validation.md#supervisor-stops-are-inconclusive)
#### [Network flakes are rerun](config/05-workflow-validation.md#network-flakes-are-rerun)
#### [Delivery refusals are held](config/05-workflow-validation.md#delivery-refusals-are-held)
#### [A red base is held, not blocked](config/05-workflow-validation.md#a-red-base-is-held-not-blocked)
#### [Agent-declared blockers stop the run](config/05-workflow-validation.md#agent-declared-blockers-stop-the-run)
#### [Owner sign-off holds the run (`owner_signoff_required`)](config/05-workflow-validation.md#owner-sign-off-holds-the-run-owner_signoff_required)

## [`[crews.<name>]` — which provider-model runs the task](config/06-crews.md#crewsname--which-provider-model-runs-the-task)
### [System work draws from the complexity pools](config/06-crews.md#system-work-draws-from-the-complexity-pools)
### [Purpose crew pools](config/06-crews.md#purpose-crew-pools)
### [Disabled crews](config/06-crews.md#disabled-crews)
### [Human crews](config/06-crews.md#human-crews)
### [The `no-drain` task tag](config/04-workflow-tags.md#the-no-drain-task-tag)
### [Per-crew credentials (`env`)](config/06-crews.md#per-crew-credentials-env)
### [Repairing a config that already names a crew with a colon](config/06-crews.md#repairing-a-config-that-already-names-a-crew-with-a-colon)

## [Provider identity and resolution](config/08-providers.md#provider-identity-and-resolution)
### [Canonical providers](config/08-providers.md#canonical-providers)
### [Resolution precedence](config/08-providers.md#resolution-precedence)
### [No silent fallback](config/08-providers.md#no-silent-fallback)

## [Provider CLI notes](config/08-providers.md#provider-cli-notes)
### [Retired providers](config/08-providers.md#retired-providers)
### [GitHub Copilot CLI](config/08-providers.md#github-copilot-cli)
### [Antigravity CLI](config/08-providers.md#antigravity-cli)
### [Muse Code CLI](config/08-providers.md#muse-code-cli)
### [MCP client registration](config/08-providers.md#mcp-client-registration)

## [Per-task crew override](config/06-crews.md#per-task-crew-override)
### [Automatic crew pools by complexity](config/06-crews.md#automatic-crew-pools-by-complexity)
#### [Weighting a pool](config/06-crews.md#weighting-a-pool)
#### [Type pools by task type and complexity](config/06-crews.md#type-pools-by-task-type-and-complexity)
### [Provider failure holds](config/07-crew-recovery.md#provider-failure-holds)
### [Provider usage limits](config/06-crews.md#provider-usage-limits)
#### [Usage-pressure draws](config/06-crews.md#usage-pressure-draws)
#### [Budgets for providers that report no usage](config/06-crews.md#budgets-for-providers-that-report-no-usage)
### [Final recovery pool](config/07-crew-recovery.md#final-recovery-pool)
### [PR auto-fix repairs](config/07-crew-recovery.md#pr-auto-fix-repairs)
### [Setting `task.crew`](config/06-crews.md#setting-taskcrew)
### [What "ran" vs what "was selected"](config/06-crews.md#what-ran-vs-what-was-selected)

## [Sandbox write grants for the shared Cargo caches](config/09-sandbox.md#sandbox-write-grants-for-the-shared-cargo-caches)

## [Sandbox pseudo-tty allocation (macOS)](config/09-sandbox.md#sandbox-pseudo-tty-allocation-macos)

## [Executor `host_os`](config/08-providers.md#executor-host_os)

## [Capability labels: `machine.labels` and `requires_labels`](config/02-machine.md#capability-labels-machinelabels-and-requires_labels)

## [Executor authentication recovery probes](config/08-providers.md#executor-authentication-recovery-probes)

## [Executor inspection tools (`inspection_args`)](config/08-providers.md#executor-inspection-tools-inspection_args)

## [Executor image input (`image_input`)](config/08-providers.md#executor-image-input-image_input)

## [`[execution.env]` — the agent subprocess environment](config/10-execution.md#executionenv--the-agent-subprocess-environment)
### [Provider credentials](config/10-execution.md#provider-credentials)

## [Other sections](config/13-operations.md#other-sections)
### [Execution](config/10-execution.md#execution)
### [`[review]` and `[operation]` — automatic review](config/11-review.md#review-and-operation--automatic-review)
#### [Owed host evidence](config/11-review.md#owed-host-evidence)
#### [Distributed PR delivery](config/11-review.md#distributed-pr-delivery)
### [`[[completion.hold]]` — keep risky completions in review](config/11-review.md#completionhold--keep-risky-completions-in-review)
### [`[pr]` — pull requests](config/12-delivery.md#pr--pull-requests)
### [`[commit]` and `[branch]` — commit messages and branch names](config/12-delivery.md#commit-and-branch--commit-messages-and-branch-names)
#### [The commit-message standard](config/12-delivery.md#the-commit-message-standard)
### [Delivery templates: `[pr]`, `[commit]` and `[branch]`](config/12-delivery.md#delivery-templates-pr-commit-and-branch)
### [Housekeeping](config/13-operations.md#housekeeping)
### [`[jobs]` — failing-job warning](config/13-operations.md#jobs--failing-job-warning)
### [Fleet notices — fixed limits](config/13-operations.md#fleet-notices--fixed-limits)
### [GitHub run-log cache — fixed limits](config/13-operations.md#github-run-log-cache--fixed-limits)
### [`[machine.github_quota]` — the host's GitHub API quota](config/02-machine.md#machinegithub_quota--the-hosts-github-api-quota)
### [`[security_alert_sweep]` — security finding severity](config/13-operations.md#security_alert_sweep--security-finding-severity)
### [Path leases](config/03-workflow.md#path-leases)
### [`[experiments]` — experiments over agent treatments](config/14-extensions.md#experiments--experiments-over-agent-treatments)
### [Crew memory — per-model memory (dormant, experiment-only)](config/14-extensions.md#crew-memory--per-model-memory-dormant-experiment-only)
### [`[seeding]` — which shipped defaults a workspace carries](config/14-extensions.md#seeding--which-shipped-defaults-a-workspace-carries)
#### [Workspace presets](config/14-extensions.md#workspace-presets)

## [Plugins — `.orbit/plugins.yaml` and `[plugins.<ns>]`](config/14-extensions.md#plugins--orbitpluginsyaml-and-pluginsns)

## [Validation and errors](config/15-validation.md#validation-and-errors)
