//! Job dispatch's side of the task-owned job ports [ORB-17936].
//!
//! [`TaskPort`] implements the crew-pool, publication, run-read and dispatch
//! ports that `task` owns; each lives in its own sibling module, bound in
//! `app::port`.

use crate::OrbitRuntime;

/// Run's implementation of the task-owned job ports.
pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);
