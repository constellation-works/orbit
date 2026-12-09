//! Output code that two or more commands share: the sink, tables, color,
//! payloads, the renderer, JSON payloads, and the closed-stdout guard.

pub mod color;
pub mod json;
pub mod payload;
pub mod pipe;
pub(crate) mod record_actor;
pub mod render;
pub mod sink;
pub mod table;
pub mod timestamp;
pub(crate) mod wrap;
#[cfg(test)]
// Keep tests last for the module-order gate; rustfmt otherwise reorders this declaration.
#[rustfmt::skip]
mod tests;
