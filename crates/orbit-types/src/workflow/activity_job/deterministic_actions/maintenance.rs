#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "macro_rules! maintenance_actions must precede its pub(super) use re-export in lexical macro scope"
)]

macro_rules! maintenance_actions {
    ($collect:ident, $state:tt) => {
        $collect! {
            $state;
            core {
                StoreGc = 42 => "store_gc",
                TaskPublication = 43 => "task_publication",
                RecordBacklogForecast = 47 => "record_backlog_forecast",
            }
            engine {
                WorktreeGc = 21 => "worktree_gc",
            }
        }
    };
}

pub(super) use maintenance_actions;
