#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "council_actions must precede its pub(super) re-export in lexical macro scope"
)]

macro_rules! council_actions {
    ($collect:ident, $state:tt) => {
        $collect! {
            $state;
            core {
                ActCouncilSeat = 45 => "act_council_seat",
                ActCouncilSettle = 46 => "act_council_settle",
            }
            engine {}
        }
    };
}

pub(super) use council_actions;
