//! Content-addressed blob storage, sweep helpers, timestamps, state compatibility records, and SQLite utilities including the shared migration ledger; imports `error`, `fs`, and `security`.

pub mod blob_store;
pub mod blob_sweep;
pub mod compatibility;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod timestamp;
#[cfg(test)]
// Keep tests last for the module-order gate; rustfmt otherwise reorders this declaration.
#[rustfmt::skip]
mod tests;
