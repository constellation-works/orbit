//! Keep delivery current with obsolete-base refusals and landing refreshes.

pub(super) mod obsolescence;
pub(super) mod refresh;

#[cfg(test)]
mod tests;
