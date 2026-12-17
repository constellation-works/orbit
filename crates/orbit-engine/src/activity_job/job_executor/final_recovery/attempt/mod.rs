//! Final recovery of a failed step: admission of the attempt and the conclusion
//! it reaches.

mod admit;
mod conclude;

pub(in crate::activity_job::job_executor) use admit::attempt_final_recovery;
