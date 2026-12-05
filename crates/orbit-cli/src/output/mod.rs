//! CLI command output formatting and rendering.

#![expect(
    clippy::disallowed_methods,
    reason = "the CLI output layer owns the standard streams"
)]

pub mod attention;
pub mod common;
pub mod config;
pub mod doctor;

pub mod inventory;
pub mod notice;
