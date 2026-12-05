//! Tier: leaf. Names: none.
//!
//! The live Orbit processes on this machine, read from the generation
//! participant registry of the authorities an update admits against.
//!
//! The app opens no workspace and has no `exec`: its surfaces call [`list`]
//! directly. It only reads. A participant record is what the process wrote
//! about itself (a claim); that its lock is held and which image it runs are
//! what this read observed.

mod list;

pub use list::{
    Claimed, ImageStatus, LockStatus, Observed, ProcessList, ProcessRequest, ProcessRow, list,
};

#[cfg(test)]
mod tests;
