use clap::Args;

#[derive(Args)]
pub struct WorktreeGcArgs {
    /// Perform removals; without it, only report
    #[arg(long, visible_alias = "yes", conflicts_with = "dry_run")]
    pub confirm: bool,

    /// Explicitly request the default non-destructive mode
    #[arg(long, conflicts_with = "confirm")]
    pub dry_run: bool,

    /// Restrict collection to one job run
    #[arg(long, value_name = "ID")]
    pub run: Option<String>,

    /// Restrict collection to runs finished at least this many hours ago
    #[arg(long, value_name = "HOURS")]
    pub older_than_hours: Option<u64>,

    /// Walk eligible worktrees to estimate reclaimable bytes
    #[arg(long)]
    pub estimate_bytes: bool,

    /// Reclaim `worktree.reclaim` paths and keep the checkout
    #[arg(long, alias = "target-only")]
    pub reclaim: bool,
}
