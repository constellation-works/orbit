use orbit_common::Env;

use super::spec::*;
use crate::command::{Commands, ExecuteCore};

impl Commands {
    /// Resolve all cross-cutting behavior for this command from one exhaustive
    /// declaration. Do not add a wildcard arm: exhaustiveness is the guardrail
    /// that keeps new CLI commands from silently inheriting policy defaults.
    pub fn operation(&self, env: &Env) -> CommandOperation {
        match self {
            Commands::Application(command) => {
                use super::super::application::ApplicationSubcommand;
                let (subcommand, id) = match &command.command {
                    ApplicationSubcommand::Consent(_) => ("consent", None),
                    ApplicationSubcommand::Rotate(args) => {
                        ("rotate", Some(args.consent_id.as_str()))
                    }
                    ApplicationSubcommand::Revoke(args) => {
                        ("revoke", Some(args.consent_id.as_str()))
                    }
                };
                CommandOperation::new(
                    RuntimeNeed::Required,
                    Some(admin_meta(
                        "application",
                        Some(subcommand),
                        Some("application_consent"),
                        id,
                    )),
                    None,
                    // The review app's `exec` authorizes `application` commands.
                    core_dispatch!(Application),
                )
            }
            Commands::Consensus(command) => {
                use crate::command::consensus_policy::ConsensusSubcommand;
                let (runtime_need, target_type, target) = match &command.command {
                    ConsensusSubcommand::Lead { seat } => {
                        (RuntimeNeed::Required, "resident_seat", Some(seat.as_str()))
                    }
                    ConsensusSubcommand::Show
                    | ConsensusSubcommand::Explain(_)
                    | ConsensusSubcommand::Stats => (RuntimeNeed::ReadOnly, "config", None),
                };
                CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "consensus",
                        Some(command.command.name()),
                        Some(target_type),
                        target,
                    )),
                    None,
                    core_dispatch!(Consensus),
                )
            }
            Commands::Init(_) => CommandOperation::new(
                RuntimeNeed::Forbidden,
                Some(admin_meta("init", None, Some("config"), None)),
                None,
                dispatch_init,
            ),
            Commands::Workspace(command) => {
                use super::super::workspace::WorkspacePublicationSubcommand;
                use super::super::workspace::WorkspaceSourceRemoteSubcommand;
                use super::super::workspace::WorkspaceSubcommand;
                // `app::workspace::exec` authorizes the governed `remove` and confirmed
                // `teardown`, so no governed operation is declared here.
                let (subcommand, runtime_need) = match &command.command {
                    WorkspaceSubcommand::Init(_) => ("init", RuntimeNeed::Forbidden),
                    WorkspaceSubcommand::Sync(_) => ("sync", RuntimeNeed::Forbidden),
                    WorkspaceSubcommand::Rebind(_) => ("rebind", RuntimeNeed::Forbidden),
                    WorkspaceSubcommand::List(_) => ("list", RuntimeNeed::HostReadOnly),
                    WorkspaceSubcommand::Show(_) => ("show", RuntimeNeed::HostReadOnly),
                    // The readiness report changes no durable state (STD-01
                    // §R31): it opens the write-free runtime, as bare `orbit
                    // doctor` does, and writes no invocation audit row.
                    WorkspaceSubcommand::Readiness(_) => {
                        return CommandOperation::new(
                            RuntimeNeed::Inspection,
                            None,
                            None,
                            dispatch_workspace,
                        );
                    }
                    WorkspaceSubcommand::SourceRemote(command) => match &command.command {
                        WorkspaceSourceRemoteSubcommand::Show(_) => {
                            ("source-remote-show", RuntimeNeed::Required)
                        }
                        WorkspaceSourceRemoteSubcommand::Rebind(_) => {
                            ("source-remote-rebind", RuntimeNeed::Required)
                        }
                    },
                    WorkspaceSubcommand::ShipMode(_) => ("ship-mode", RuntimeNeed::Required),
                    WorkspaceSubcommand::Role(_) => ("role", RuntimeNeed::Required),
                    WorkspaceSubcommand::Publication(command) => match &command.command {
                        WorkspacePublicationSubcommand::Bind(_) => {
                            ("publication-bind", RuntimeNeed::Required)
                        }
                        WorkspacePublicationSubcommand::Show(_) => {
                            ("publication-show", RuntimeNeed::Required)
                        }
                        WorkspacePublicationSubcommand::Rebind(_) => {
                            ("publication-rebind", RuntimeNeed::Required)
                        }
                        WorkspacePublicationSubcommand::Remove(_) => {
                            ("publication-remove", RuntimeNeed::Required)
                        }
                    },
                    WorkspaceSubcommand::Remove(_) => ("remove", RuntimeNeed::Required),
                    WorkspaceSubcommand::Teardown(_) => ("teardown", RuntimeNeed::Required),
                };
                let mut operation = CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "workspace",
                        Some(subcommand),
                        Some("workspace"),
                        None,
                    )),
                    None,
                    dispatch_workspace,
                );
                operation.workspace_rebind =
                    matches!(&command.command, WorkspaceSubcommand::Rebind(_));
                operation
            }
            Commands::Config(command) => {
                use super::super::config::ConfigSubcommand;
                let subcommand = match &command.command {
                    ConfigSubcommand::Show(_) => "show",
                    ConfigSubcommand::Get(_) => "get",
                    ConfigSubcommand::Set(_) => "set",
                    ConfigSubcommand::Keys(_) => "keys",
                    ConfigSubcommand::Path(_) => "path",
                    ConfigSubcommand::BrowserKit(command) => {
                        return browser_kit_operation(command);
                    }
                };
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Required,
                    Some(admin_meta("config", Some(subcommand), Some("config"), None)),
                    None,
                    dispatch_config,
                );
                if let ConfigSubcommand::Set(args) = &command.command {
                    operation.config_set_global = Some(args.global);
                }
                operation
            }
            Commands::Host(command) => {
                use super::super::host::HostSubcommand;
                let (subcommand, target_id) = match &command.command {
                    HostSubcommand::Add(args) => ("add", Some(args.ssh_target.as_str())),
                    HostSubcommand::List(_) => ("list", None),
                    HostSubcommand::Show(args) => ("show", Some(args.host.as_str())),
                    HostSubcommand::Rename(args) => ("rename", Some(args.host.as_str())),
                    HostSubcommand::Offline(args) => ("offline", Some(args.target.host.as_str())),
                    HostSubcommand::Online(args) => ("online", Some(args.host.as_str())),
                    HostSubcommand::Remove(args) => ("remove", Some(args.host.as_str())),
                };
                CommandOperation::new(
                    // The host file is machine-global; no workspace is opened.
                    RuntimeNeed::Forbidden,
                    Some(admin_meta(
                        "host",
                        Some(subcommand),
                        Some("host"),
                        target_id,
                    )),
                    None,
                    dispatch_host,
                )
            }
            Commands::BrowserKit(command) => browser_kit_operation(command),
            Commands::Migrate(command) => {
                let mut operation = CommandOperation::new(
                    if command.applies() {
                        RuntimeNeed::Required
                    } else {
                        RuntimeNeed::Forbidden
                    },
                    Some(admin_meta("migrate", None, Some("workspace"), None)),
                    None,
                    dispatch_migrate,
                );
                operation.skip_generation_pin = !command.confirm;
                operation
            }
            Commands::Update(_) => {
                let mut operation = CommandOperation::new(
                    // Forbidden, not merely unused: opening a workspace here would
                    // auto-apply *this* binary's migrations, when the whole point
                    // is to let the replacement binary apply its own.
                    RuntimeNeed::Forbidden,
                    Some(admin_meta("update", None, Some("installation"), None)),
                    None,
                    dispatch_update,
                );
                operation.skip_generation_pin = true;
                operation
            }
            Commands::Ps(_) => {
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Forbidden,
                    Some(admin_meta("ps", None, Some("process"), None)),
                    None,
                    dispatch_ps,
                );
                // Joining an authority could be refused while an update is
                // pending, which is when the list is wanted.
                operation.skip_generation_pin = true;
                operation
            }
            Commands::Run(command) => {
                use super::super::run::RunSubcommand;
                let (subcommand, target_type, target_id, runtime_need) = match &command.command {
                    RunSubcommand::Auto(_) => (
                        "auto",
                        Some("workflow"),
                        Some("auto"),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Ship(_) => (
                        "ship",
                        Some("workflow"),
                        Some("ship"),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::TaskPilot(_) => (
                        "task-pilot",
                        Some("workflow"),
                        Some("task-pilot"),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Readiness(_) => (
                        "readiness",
                        Some("workspace"),
                        Some("auto_readiness"),
                        RuntimeNeed::ReadOnly,
                    ),
                    RunSubcommand::Profiles(_) => (
                        "profiles",
                        Some("host"),
                        Some("resource_profiles"),
                        RuntimeNeed::ReadOnly,
                    ),
                    RunSubcommand::History(args) => (
                        "history",
                        Some("job_run"),
                        args.job_id.as_deref(),
                        RuntimeNeed::ReadOnly,
                    ),
                    RunSubcommand::Show(args) => (
                        "show",
                        Some("job_run"),
                        args.run_id.as_deref(),
                        RuntimeNeed::ReadOnly,
                    ),
                    RunSubcommand::Logs(args) => (
                        "logs",
                        Some("job_run"),
                        args.run_id.as_deref(),
                        observation_runtime_need(args.no_reconcile),
                    ),
                    RunSubcommand::Events(args) => (
                        "events",
                        Some("job_run"),
                        args.run_id.as_deref(),
                        observation_runtime_need(args.no_reconcile),
                    ),
                    RunSubcommand::Trace(args) => (
                        "trace",
                        Some("job_run"),
                        args.run_id.as_deref(),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Settlements(args) => (
                        "settlements",
                        Some("execution_claim"),
                        None,
                        observation_runtime_need(args.no_reconcile),
                    ),
                    RunSubcommand::SettlementsHydrate(_) => (
                        "settlements-hydrate",
                        Some("execution_claim"),
                        None,
                        RuntimeNeed::ReadOnly,
                    ),
                    RunSubcommand::Cancel(args) => (
                        "cancel",
                        Some("job_run"),
                        Some(args.run_id.as_str()),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Concurrency(args) => (
                        "concurrency",
                        Some("job_run"),
                        Some(args.run_id.as_str()),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Extend(args) => (
                        "extend",
                        Some("job_run"),
                        Some(args.run_id.as_str()),
                        RuntimeNeed::Required,
                    ),
                    RunSubcommand::Job(args) => (
                        "job",
                        Some("job"),
                        Some(args.job_id.as_str()),
                        RuntimeNeed::Required,
                    ),
                };
                CommandOperation::new(
                    runtime_need,
                    Some(admin_meta("run", Some(subcommand), target_type, target_id)),
                    None,
                    dispatch_run,
                )
            }
            Commands::Gc(command) => {
                use super::super::gc::GcTarget;
                let (target, runtime_need) = match &command.target {
                    GcTarget::Worktrees(_) => ("worktrees", RuntimeNeed::Required),
                    // Tmp GC must observe pending/running/retrying rows without bootstrap
                    // reconciliation turning stale owners into terminal runs.
                    GcTarget::Tmp(_) => ("tmp", RuntimeNeed::ReadOnly),
                    // Host-level leftovers outside any run; nothing to reconcile.
                    GcTarget::Deployments(_) => ("deployments", RuntimeNeed::ReadOnly),
                    GcTarget::Audit(_) => ("audit", RuntimeNeed::Required),
                    GcTarget::Runs(_) => ("runs", RuntimeNeed::Required),
                    GcTarget::Journal(_) => ("journal", RuntimeNeed::Required),
                };
                CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "gc",
                        Some(target),
                        Some("garbage"),
                        Some(target),
                    )),
                    None,
                    // The gc app's `exec` authorizes a reaping `--confirm`.
                    core_dispatch!(Gc),
                )
            }
            Commands::Clock(command) => {
                use super::super::clock::ClockSubcommand;
                let subcommand = match &command.command {
                    ClockSubcommand::Status => "status",
                    ClockSubcommand::Pause => "pause",
                    ClockSubcommand::Enable => "enable",
                    ClockSubcommand::Repair => "repair",
                    ClockSubcommand::Set { .. } => "set",
                    ClockSubcommand::Tick(_) => "tick",
                };
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Forbidden,
                    Some(admin_meta(
                        "clock",
                        Some(subcommand),
                        Some("clock"),
                        Some("host"),
                    )),
                    None,
                    dispatch_clock,
                );
                if matches!(command.command, ClockSubcommand::Tick(_)) {
                    operation.rotates_jsonl_on_start = true;
                    operation.is_clock_tick = true;
                    operation.participant_role =
                        orbit_common::fs::generation::ParticipantRole::Clock;
                }
                operation
            }
            Commands::Sweep(_) => {
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Forbidden,
                    Some(admin_meta(
                        "clock",
                        Some("tick"),
                        Some("clock"),
                        Some("host"),
                    )),
                    None,
                    dispatch_sweep,
                );
                operation.rotates_jsonl_on_start = true;
                operation.is_clock_tick = true;
                operation.participant_role = orbit_common::fs::generation::ParticipantRole::Clock;
                operation
            }
            Commands::Routine(command) => {
                use super::super::routine::RoutineSubcommand;
                // The two governed verbs open a runtime so the routine app's
                // `exec` can decide and audit; the rest stay runtime-free.
                let (subcommand, target_id, toggle) = match &command.command {
                    RoutineSubcommand::List(_) => ("list", None, None),
                    RoutineSubcommand::Show(_) => ("show", None, None),
                    RoutineSubcommand::Pause(_) => ("pause", None, None),
                    RoutineSubcommand::Resume(_) => ("resume", None, None),
                    RoutineSubcommand::Init(_) => ("init", None, None),
                    RoutineSubcommand::Breaker(args) => ("breaker", Some(args.name()), None),
                    RoutineSubcommand::Enable(args) => {
                        ("enable", Some(args.name.as_str()), Some("enable"))
                    }
                    RoutineSubcommand::Disable(args) => {
                        ("disable", Some(args.name.as_str()), Some("disable"))
                    }
                };
                let runtime_need = if toggle.is_some() {
                    RuntimeNeed::Required
                } else {
                    RuntimeNeed::Forbidden
                };
                let mut meta = admin_meta("routine", Some(subcommand), Some("routine"), target_id);
                // Carry the requested state like the dashboard toggle's audit row.
                meta.arguments_json = toggle
                    .map(|verb| serde_json::json!({ "enabled": verb == "enable" }).to_string());
                // A breaker reset or bypass names its action in the audit row.
                if let RoutineSubcommand::Breaker(args) = &command.command {
                    meta.arguments_json =
                        Some(serde_json::json!({ "action": args.action() }).to_string());
                }
                // The routine app's `exec` authorizes `enable` and `disable`.
                CommandOperation::new(runtime_need, Some(meta), None, dispatch_routine)
            }
            Commands::Script(command) => {
                use super::super::script::ScriptSubcommand;
                let (subcommand, target_id, runtime_need) = match &command.command {
                    ScriptSubcommand::List(_) => ("list", None, RuntimeNeed::ReadOnly),
                    ScriptSubcommand::Show(args) => {
                        ("show", Some(args.name.as_str()), RuntimeNeed::ReadOnly)
                    }
                    ScriptSubcommand::Grant(args) => {
                        ("grant", Some(args.name.as_str()), RuntimeNeed::Required)
                    }
                    ScriptSubcommand::Revoke(args) => {
                        ("revoke", Some(args.name.as_str()), RuntimeNeed::Required)
                    }
                    ScriptSubcommand::History(args) => {
                        ("history", Some(args.name.as_str()), RuntimeNeed::ReadOnly)
                    }
                };
                CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "script",
                        Some(subcommand),
                        Some("script"),
                        target_id,
                    )),
                    None,
                    core_dispatch!(Script),
                )
            }
            Commands::Task(command) => {
                use super::super::task::TaskInvocation;
                use super::super::task::TaskPublicationSubcommand;
                use super::super::task::TaskSubcommand;
                let (subcommand, target_type, target_id) = match &command.command {
                    // The registry-derived task verbs take their runtime need,
                    // audit metadata and id routing from the spec.
                    TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) => {
                        let mut operation =
                            task_operation(invocation, boxed_context_dispatch!(Task));
                        operation.retry_owner_workspace =
                            crate::command::task::operation::retry_owner_workspace(
                                &command.command,
                            )
                            .map(ToOwned::to_owned);
                        return operation;
                    }
                    TaskSubcommand::Operation(TaskInvocation::Contention(_)) => {
                        ("locks-contention", None, None)
                    }
                    TaskSubcommand::Flow(_) => ("flow", None, None),
                    TaskSubcommand::Archive(args) => {
                        ("archive", Some("task"), Some(args.id.as_str()))
                    }
                    TaskSubcommand::Export(_) => ("export", None, None),
                    TaskSubcommand::Import(args) => (
                        "import",
                        None,
                        Some(args.archive.to_str().unwrap_or_default()),
                    ),
                    TaskSubcommand::Publication(command) => match &command.command {
                        TaskPublicationSubcommand::Publish(_) => {
                            ("publication-publish", Some("workspace"), None)
                        }
                        TaskPublicationSubcommand::Status(_) => {
                            ("publication-status", Some("workspace"), None)
                        }
                        TaskPublicationSubcommand::Inspect(_) => {
                            ("publication-inspect", Some("publication"), None)
                        }
                        TaskPublicationSubcommand::Restore(_) => {
                            ("publication-restore", Some("workspace"), None)
                        }
                    },
                    TaskSubcommand::RecheckBlocked(_) => ("recheck-blocked", None, None),
                    TaskSubcommand::SettleMerged(args) => (
                        "settle-merged",
                        args.id.as_ref().map(|_| "task"),
                        args.id.as_deref(),
                    ),
                    TaskSubcommand::Reindex(_) => ("reindex", None, None),
                };
                let runtime_need = match &command.command {
                    TaskSubcommand::Flow(_) => RuntimeNeed::ReadOnly,
                    TaskSubcommand::RecheckBlocked(args) if !args.confirm => RuntimeNeed::ReadOnly,
                    // Every other task verb keeps cwd (or `--workspace`) as its
                    // binding: only a read addressed by a globally unique ID can
                    // be routed from the ID alone.
                    _ => RuntimeNeed::Required,
                };
                // The task app's `exec` authorizes the command and writes
                // its audit row; the metadata here covers a refusal before
                // the command reaches it, and lock contention, which has no
                // app yet.
                let mut operation = CommandOperation::new(
                    runtime_need,
                    Some(admin_meta("task", Some(subcommand), target_type, target_id)),
                    None,
                    boxed_context_dispatch!(Task),
                );
                operation.retry_owner_workspace =
                    crate::command::task::operation::retry_owner_workspace(&command.command)
                        .map(ToOwned::to_owned);
                operation
            }
            Commands::Search(command) => {
                let mut operation = registry_operation(&command.query, core_dispatch!(Search));
                if command.command.is_some() {
                    operation.runtime_need = RuntimeNeed::Required;
                }
                if let Some(meta) = &mut operation.audit_meta {
                    meta.subcommand = Some(command.audit_subcommand());
                }
                operation
            }
            // ADR-0209 bearing 1 [ORB-10358]: friction is registry-driven, so
            // runtime need and audit metadata derive from its spec. A new
            // friction verb needs no edit here. It runs through the friction
            // app's `exec`, which authorizes it and writes its audit row; the
            // metadata here covers a refusal before the command reaches it.
            Commands::Friction(command) => {
                registry_operation(&command.command, core_dispatch!(Friction))
            }
            // Decision requests are registry-driven like friction; the
            // answer verb's write effect makes its runtime need required.
            // They run through the task app's `exec`. Answering, reversing
            // and marking a rule auto are the operator's: `exec` authorizes
            // them and applies each as a human write.
            Commands::Decision(command) => {
                registry_operation(&command.command, core_dispatch!(Decision))
            }
            Commands::Audit(_) => {
                // `audit` emits no command-level audit row (it would audit
                // reads of the audit log); `app::audit::exec` authorizes
                // `audit prune --confirm`, so a denial is recorded only by
                // the authorization row the decision itself writes.
                CommandOperation::new(RuntimeNeed::Required, None, None, core_dispatch!(Audit))
            }
            // Fleet notices are registry-driven like friction.
            Commands::Notice(command) => {
                registry_operation(&command.command, core_dispatch!(Notice))
            }
            // Resident mandates are registry-driven like notices.
            Commands::Evolution(command) => {
                registry_operation(&command.command, core_dispatch!(Evolution))
            }
            Commands::Resident(command) => {
                registry_operation(&command.command, core_dispatch!(Resident))
            }
            // Experiments are registry-driven like friction.
            Commands::Experiment(command) => {
                registry_operation(&command.command, core_dispatch!(Experiment))
            }
            // Codebase analytics is registry-driven like friction.
            Commands::Attention(command) => {
                let mut operation = registry_operation(&command.query, core_dispatch!(Attention));
                operation.runtime_need = RuntimeNeed::HostReadOnly;
                operation
            }
            Commands::Codebase(command) => {
                registry_operation(&command.command, core_dispatch!(Codebase))
            }
            // The agent scorecards are registry-driven like codebase.
            Commands::Agents(command) => {
                use super::super::agents::AgentsSubcommand;
                match &command.command {
                    AgentsSubcommand::Operation(invocation) => {
                        registry_operation(invocation, core_dispatch!(Agents))
                    }
                    // The ranking reads the scan; calibration writes the
                    // workspace's season file and audits as an admin action.
                    AgentsSubcommand::Rank(args) => match &args.action {
                        None => CommandOperation::new(
                            RuntimeNeed::ReadOnly,
                            None,
                            None,
                            core_dispatch!(Agents),
                        ),
                        Some(_) => CommandOperation::new(
                            RuntimeNeed::Required,
                            Some(admin_meta(
                                "agents",
                                Some("rank-calibrate"),
                                Some("rank_season"),
                                None,
                            )),
                            None,
                            core_dispatch!(Agents),
                        ),
                    },
                    // The probe submits one canary run per crew, so it opens
                    // the full runtime and audits as an admin action.
                    AgentsSubcommand::VisionProbe(_) => CommandOperation::new(
                        RuntimeNeed::Required,
                        Some(admin_meta(
                            "agents",
                            Some("vision-probe"),
                            Some("crew"),
                            None,
                        )),
                        None,
                        core_dispatch!(Agents),
                    ),
                }
            }
            Commands::Log(_) => CommandOperation::new(
                RuntimeNeed::Required,
                Some(admin_meta("log", Some("tail"), Some("log_feed"), None)),
                None,
                core_dispatch!(Log),
            ),
            Commands::Doctor(command) => {
                use super::super::doctor::DoctorSubcommand;
                // Inspection avoids reconciliation on open: the bare report
                // changes no durable state (STD-01 §R31), so it opens the
                // write-free runtime and creates or migrates no store before
                // it audits. Receipt compaction and the repair flags need the
                // full runtime and its writable generation gate.
                let (subcommand, target_type, target_id, runtime_need) = match &command.command {
                    None => (
                        None,
                        "workspace",
                        None,
                        if command.repairs.any_requested() {
                            RuntimeNeed::Required
                        } else {
                            RuntimeNeed::Inspection
                        },
                    ),
                    Some(DoctorSubcommand::AdmissionReceipts(args)) => (
                        Some("admission-receipts"),
                        "workspace",
                        None,
                        if args.compact {
                            RuntimeNeed::Required
                        } else {
                            RuntimeNeed::ReadOnly
                        },
                    ),
                    Some(DoctorSubcommand::Providers(_)) => {
                        (Some("providers"), "executor", None, RuntimeNeed::ReadOnly)
                    }
                    Some(DoctorSubcommand::FsAccess(args)) => (
                        Some("fs-access"),
                        "policy",
                        Some(args.profile.as_str()),
                        RuntimeNeed::ReadOnly,
                    ),
                };
                let mut operation = CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "doctor",
                        subcommand,
                        Some(target_type),
                        target_id,
                    )),
                    None,
                    core_env_dispatch!(Doctor),
                );
                operation.doctor_degraded = Some(|command, root, error| match command {
                    Commands::Doctor(doctor) => doctor.degraded_report(root, error),
                    _ => None,
                });
                operation
            }
            Commands::AutoTask(command) => {
                registry_operation(&command.command, core_dispatch!(AutoTask))
            }
            // Condition explain is registry-driven like crew.
            Commands::Automation(command) => {
                registry_operation(&command.command, core_dispatch!(Automation))
            }
            Commands::Job(command) => {
                use super::super::job::JobSubcommand;
                let (subcommand, target_id, job_run_id) = match &command.command {
                    JobSubcommand::List(_) => ("list", None, None),
                    JobSubcommand::Show(args) => ("show", Some(args.job_id.as_str()), None),
                    JobSubcommand::Run(args) => ("run", Some(args.job_id.as_str()), None),
                    JobSubcommand::Replay(args) => (
                        "replay",
                        Some(args.run_id.as_str()),
                        Some(args.run_id.as_str()),
                    ),
                    JobSubcommand::Resume(args) => (
                        "resume",
                        Some(args.run_id.as_str()),
                        Some(args.run_id.as_str()),
                    ),
                    JobSubcommand::RunPipelineWorker(args) => (
                        "run-pipeline-worker",
                        Some(args.run_id.as_str()),
                        Some(args.run_id.as_str()),
                    ),
                };
                let target_type =
                    if matches!(subcommand, "replay" | "resume" | "run-pipeline-worker") {
                        "job_run"
                    } else {
                        "job"
                    };
                let mut meta = admin_meta("job", Some(subcommand), Some(target_type), target_id);
                meta.job_run_id = job_run_id.map(String::from);
                let runtime_need = if matches!(command.command, JobSubcommand::RunPipelineWorker(_))
                {
                    RuntimeNeed::PipelineWorker
                } else {
                    RuntimeNeed::Required
                };
                let mut operation =
                    CommandOperation::new(runtime_need, Some(meta), None, core_dispatch!(Job));
                if matches!(command.command, JobSubcommand::RunPipelineWorker(_)) {
                    operation.participant_role =
                        orbit_common::fs::generation::ParticipantRole::Drain;
                }
                operation
            }
            Commands::Tool(command) => tool_operation(command, env),
            // `orbit <ns> <verb>` is `orbit tool run <ns>.<verb>` in another
            // spelling (§4.6), so it declares the same operation: the same
            // runtime need, the same audit row, and the same dispatch into
            // `ToolRunArgs`. A second, group-specific policy here is exactly
            // the drift the two spellings must not have.
            Commands::PluginGroup(invocation) => {
                let args = &invocation.tool_run;
                CommandOperation::new(
                    RuntimeNeed::Required,
                    Some(CommandMeta {
                        command: "tool".to_string(),
                        subcommand: Some("run".to_string()),
                        tool_name: Some(args.name.clone()),
                        target_type: Some("tool".to_string()),
                        target_id: Some(args.name.clone()),
                        role: tool_run_actor_role(args, env),
                        arguments_json: None,
                        job_run_id: None,
                    }),
                    Some(false),
                    |command, context| match command {
                        Commands::PluginGroup(invocation) => invocation
                            .execute(|args| args.execute_with_env(context.core()?, context.env)),
                        _ => dispatch_mismatch("PluginGroup"),
                    },
                )
                .plugin_callback_entry_point(true)
            }
            Commands::Plugin(command) => {
                use super::super::plugin::{PluginSecretSubcommand, PluginSubcommand};
                let (subcommand, target_id) = match &command.command {
                    PluginSubcommand::Add(args) => ("add", Some(args.source.clone())),
                    PluginSubcommand::Upgrade(args) => ("upgrade", Some(args.name.clone())),
                    PluginSubcommand::Enable(args) => ("enable", Some(args.name.clone())),
                    PluginSubcommand::Disable(args) => ("disable", Some(args.name.clone())),
                    PluginSubcommand::Remove(args) => ("remove", Some(args.name.clone())),
                    PluginSubcommand::List(_) => ("list", None),
                    PluginSubcommand::Show(args) => ("show", Some(args.name.clone())),
                    PluginSubcommand::Doctor => ("doctor", None),
                    PluginSubcommand::Secret(command) => {
                        let (subcommand, plugin) = command.command.audit_identity();
                        (subcommand, Some(plugin.to_string()))
                    }
                    PluginSubcommand::Validate(args) => {
                        ("validate", Some(args.dir.to_string_lossy().into_owned()))
                    }
                    PluginSubcommand::Test(args) => {
                        ("test", Some(args.dir.to_string_lossy().into_owned()))
                    }
                    PluginSubcommand::Scaffold(args) => ("scaffold", Some(args.namespace.clone())),
                    PluginSubcommand::Sync(_) => ("sync", None),
                    PluginSubcommand::Migrate(args) => ("migrate", Some(args.binary.clone())),
                };
                // `list`, `show`, `doctor`, `validate`, `scaffold` and
                // `secret list` only read Orbit state — `scaffold` writes a
                // new directory, never a record — while `test` records the
                // certification it earned and the rest write the host's plugin
                // records, install root or secret store. No `secret` verb is a
                // callback entry point, so a plugin backend is refused all of
                // them with `policy_denied`.
                let runtime_need = match &command.command {
                    PluginSubcommand::List(_)
                    | PluginSubcommand::Show(_)
                    | PluginSubcommand::Doctor
                    | PluginSubcommand::Scaffold(_)
                    | PluginSubcommand::Validate(_) => RuntimeNeed::PluginReadOnly,
                    PluginSubcommand::Secret(secret)
                        if matches!(secret.command, PluginSecretSubcommand::List(_)) =>
                    {
                        RuntimeNeed::PluginReadOnly
                    }
                    PluginSubcommand::Sync(args) if args.dry_run => RuntimeNeed::ReadOnly,
                    _ => RuntimeNeed::Required,
                };
                CommandOperation::new(
                    runtime_need,
                    Some(admin_meta(
                        "plugin",
                        Some(subcommand),
                        Some("plugin"),
                        target_id.as_deref(),
                    )),
                    None,
                    |command, context| match command {
                        Commands::Plugin(command) => {
                            command.execute_with_env(context.core()?, context.env)
                        }
                        _ => dispatch_mismatch("Plugin"),
                    },
                )
            }
            Commands::Mcp(command) => {
                use super::super::mcp::McpSubcommand;
                let subcommand = match &command.command {
                    McpSubcommand::Init(_) => "init",
                    McpSubcommand::Remove(_) => "remove",
                    McpSubcommand::Serve(_) => "serve",
                    McpSubcommand::Listen(_) => "listen",
                };
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Forbidden,
                    Some(admin_meta("mcp", Some(subcommand), Some("mcp"), None)),
                    None,
                    dispatch_mcp,
                )
                // Only `serve`: a stdio server a backend starts for itself
                // answers `tools/call` through the same callback allowlist.
                // `init`/`remove` rewrite client configs and `listen` opens a
                // TCP port, neither of which is a callback.
                .plugin_callback_entry_point(matches!(&command.command, McpSubcommand::Serve(_)));
                match &command.command {
                    McpSubcommand::Serve(serve) => {
                        operation.rotates_jsonl_on_start = true;
                        operation.participant_role =
                            orbit_common::fs::generation::ParticipantRole::McpServe;
                        if !matches!(serve.mode, Some(crate::command::mcp::ServeMode::Remote))
                            && orbit_mcp::stdin_supports_handover()
                        {
                            operation.handover_capability =
                                Some(orbit_common::fs::generation::RESUME_MCP_STDIO);
                        }
                    }
                    McpSubcommand::Listen(_) => {
                        operation.rotates_jsonl_on_start = true;
                        operation.participant_role =
                            orbit_common::fs::generation::ParticipantRole::McpListen;
                    }
                    McpSubcommand::Init(_) | McpSubcommand::Remove(_) => {}
                }
                operation
            }
            Commands::Web(command) => {
                use super::super::web::WebSubcommand;
                let subcommand = match &command.command {
                    WebSubcommand::Serve(_) => "serve",
                    WebSubcommand::Connect(_) => "connect",
                };
                let mut operation = CommandOperation::new(
                    RuntimeNeed::Forbidden,
                    Some(admin_meta("web", Some(subcommand), Some("dashboard"), None)),
                    None,
                    dispatch_web,
                );
                if matches!(command.command, WebSubcommand::Serve(_)) {
                    operation.rotates_jsonl_on_start = true;
                    operation.participant_role =
                        orbit_common::fs::generation::ParticipantRole::Dashboard;
                }
                operation
            }
            Commands::Skill(command) => {
                use super::super::skill::SkillSubcommand;
                let (subcommand, target_id) = match &command.command {
                    SkillSubcommand::List(_) => ("list", None),
                    SkillSubcommand::Show(args) => ("show", Some(args.name.as_str())),
                    SkillSubcommand::Doctor(_) => ("doctor", None),
                    SkillSubcommand::Link(_) => ("link", None),
                    SkillSubcommand::Unlink(_) => ("unlink", None),
                };
                CommandOperation::new(
                    RuntimeNeed::Required,
                    Some(admin_meta(
                        "skill",
                        Some(subcommand),
                        Some("skill"),
                        target_id,
                    )),
                    None,
                    core_dispatch!(Skill),
                )
            }
        }
    }
}
