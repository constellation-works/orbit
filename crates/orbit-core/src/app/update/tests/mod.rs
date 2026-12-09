//! Sibling unit tests for the `orbit update` pipeline.

#[cfg(unix)]
mod converge;
mod fixture;
mod flow;
#[cfg(unix)]
mod observation;
mod stage;
