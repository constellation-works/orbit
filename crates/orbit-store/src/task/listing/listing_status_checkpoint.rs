//! A hook run inside [`crate::task::TaskV2Store::listing_status_index`], after candidate
//! selection and before the dependency status lookup, so a test can publish
//! the archive index row in between and prove the listing still projects the
//! completed dependency as done without waiting.

use std::cell::RefCell;
use std::collections::BTreeMap;

type Counts = BTreeMap<(String, &'static str), usize>;

thread_local! {
    static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static COUNTS: RefCell<Counts> = const { RefCell::new(BTreeMap::new()) };
}

pub(crate) fn clear_counts() {
    COUNTS.with(|counts| counts.borrow_mut().clear());
}

pub(crate) fn count(id: &str, operation: &'static str) -> usize {
    COUNTS.with(|counts| {
        *counts
            .borrow()
            .get(&(id.to_string(), operation))
            .unwrap_or(&0)
    })
}

pub(super) fn record(id: &str, operation: &'static str) {
    COUNTS.with(|counts| {
        *counts
            .borrow_mut()
            .entry((id.to_string(), operation))
            .or_default() += 1
    });
}

/// Run `hook` once, in the next listing status lookup on this thread.
pub(crate) fn set(hook: impl FnOnce() + 'static) {
    HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

pub(super) fn run() {
    if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}
