use clap::Args;

#[derive(Args)]
#[command(
    after_help = "Without --confirm this only reports. Prepared, committed and aborted rows, \
                  and each task's newest applied row, are never deleted.\n\n\
                  Examples:\n  \
                  orbit gc journal\n  \
                  orbit gc journal --confirm --json",
    after_long_help = "Without --confirm this only reports. Prepared, committed and aborted \
                  rows and each task’s newest applied row are never deleted. Details: installed \
                  orbit skill reference `cli-command-help-details.md`.\n\n\
                       How rows are selected and deleted, and how freed pages return to the \
                       filesystem: installed orbit-setup skill \
                       `references/maintenance-storage.md`.\n\n\
                       Examples:\n  \
                       orbit gc journal\n  \
                       orbit gc journal --confirm --json"
)]
pub struct JournalGcArgs {
    /// Delete what the plan lists; without this flag the command only reports
    #[arg(long, visible_alias = "apply")]
    pub confirm: bool,

    /// Retention window in days (default 14)
    #[arg(long, value_name = "DAYS")]
    pub older_than_days: Option<u32>,
}
