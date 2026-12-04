//! Sibling unit tests mirroring source filenames (see
//! `docs/design-patterns/test_layout.md`); moved with their modules from
//! orbit-core in [ORB-10016].

pub(crate) mod lib;

#[cfg(target_os = "linux")]
mod linux_host;
mod worker_coordination;
