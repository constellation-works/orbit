use clap::{Args, Subcommand};
use orbit_core::Core;

use super::list::JobListArgs;
use super::show::JobShowArgs;
use crate::command::CommandOut;
use crate::command::ExecuteCore;
use crate::command::run::{JobReplayArgs, JobResumeArgs, JobRunPipelineWorkerArgs};

#[derive(Args)]
#[command(about = "List, show, replay and resume job workflows")]
pub struct JobCommand {
    #[command(subcommand)]
    pub command: JobSubcommand,
}

impl ExecuteCore for JobCommand {
    fn execute(self, core: &Core) -> CommandOut {
        self.command.execute(core)
    }
}

#[derive(Subcommand)]
pub enum JobSubcommand {
    /// List all registered jobs
    List(JobListArgs),
    /// Show details of a specific job
    Show(JobShowArgs),
    /// Replay a previous job run from step 0 using the current job definition
    Replay(JobReplayArgs),
    /// Submit a detached resume of an interrupted job run from its step checkpoints
    Resume(JobResumeArgs),
    /// Internal worker entrypoint for persisted pipeline runs
    #[command(name = "run-pipeline-worker", hide = true)]
    RunPipelineWorker(JobRunPipelineWorkerArgs),
}

impl JobSubcommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self {
            JobSubcommand::List(args) => args.execute(core),
            JobSubcommand::Show(args) => args.execute(core),
            JobSubcommand::Replay(args) => args.execute(core),
            JobSubcommand::Resume(args) => args.execute(core),
            JobSubcommand::RunPipelineWorker(args) => args.execute(core),
        }
    }
}
