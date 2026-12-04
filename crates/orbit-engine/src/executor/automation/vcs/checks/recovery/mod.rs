//! Classifying failed hosted checks and recovering from them once.
//!
//! [`classify`] reads and classifies the failed jobs on the pull request's
//! head, [`act`] plans the rerun and routes the deciding class, and
//! [`dependency`] folds authenticated dependency waiters into the jobs they
//! name.

mod act;

mod classify;

mod dependency;

mod state;

pub(in crate::executor::automation::vcs) use act::recover_failed_checks;
pub(in crate::executor::automation::vcs) use state::{
    CheckRecovery, CheckRecoveryStep, failed_checks,
};
