use clap::Args;

#[derive(Args)]
#[command(
    after_help = "Without --confirm this only reports. Held and non-terminal runs stay; \
                  old forecasts are also pruned.\n\n\
                  Examples:\n  \
                  orbit gc runs\n  \
                  orbit gc runs --confirm",
    after_long_help = "Without --confirm this only reports. Held and non-terminal runs are \
                  never touched; run rows, steps and summaries remain. Old backlog forecasts \
                  are also pruned under retention rules. Details: installed orbit skill \
                  reference `cli-command-help-details.md`.\n\n\
                       Rows kept by count, and the resource-history window: installed \
                       orbit-setup skill `references/maintenance-storage.md`.\n\n\
                       Examples:\n  \
                       orbit gc runs\n  \
                       orbit gc runs --confirm"
)]
pub struct RunGcArgs {
    /// Drop what the plan lists; without this flag the command only reports
    #[arg(long, visible_alias = "apply")]
    pub confirm: bool,

    /// Retention window in days, overriding `retention.runs_days` (default 30, minimum 30)
    #[arg(long, value_name = "DAYS")]
    pub older_than_days: Option<u32>,
}
