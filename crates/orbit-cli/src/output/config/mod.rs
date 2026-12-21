//! Human and structured output for `orbit config` (`show`, `get`, `set`,
//! `keys`, and `path`), including terminal-width fitting for `orbit config show`.

mod crew;
mod json;
mod payload;
mod text;

// The binary uses the payload builders and the integration rendering boundary
// in `tests/output` uses the text types, so each build leaves one side unused.
#[allow(unused_imports)]
pub(crate) use payload::{
    ConfigShowDetail, get_payload, keys_payload, path_payload, set_payload, set_requested_payload,
    show_payload,
};
// tests/output uses the text types; the binary build leaves them unused.
#[allow(unused_imports)]
pub(crate) use text::{ConfigShow, config_show_block};
