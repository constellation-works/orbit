use clap::Args;

#[derive(Args)]
pub struct TmpGcArgs {
    /// Remove scratch contents; without it, only report
    #[arg(long, visible_alias = "yes", conflicts_with = "dry_run")]
    pub confirm: bool,

    /// Explicitly request the default non-destructive mode
    #[arg(long, conflicts_with = "confirm")]
    pub dry_run: bool,
}
