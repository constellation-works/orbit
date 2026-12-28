//! What the act council's floor needs from the auto-task app.
//!
//! Which auto-tasks are Orbit's own reviews is read from the shipped bodies,
//! which `app::auto_task` can name and task code cannot.

/// The auto-task facts an act's floor reads, implemented by `app::auto_task`.
pub(crate) trait TaskAutoTaskPort {
    /// Whether `name` is a review automation Orbit ships.
    fn is_shipped_review(&self, name: &str) -> bool;
}
