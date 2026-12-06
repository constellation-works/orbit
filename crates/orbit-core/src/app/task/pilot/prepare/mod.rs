//! Task-pilot preparation: discover and partition the tasks a run assesses.

mod exclusion;
mod hydrate;
mod repilot;

mod required_existing;
mod run;
mod select;

#[cfg(test)]
pub(super) use hydrate::hydration_test_hook;
pub(crate) use run::prepare;
