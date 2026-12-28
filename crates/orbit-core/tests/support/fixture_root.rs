//! Parents for disposable fixture roots, always on their physical path.
//!
//! macOS spells its temporary directories through links (`/var` and `/tmp` lead
//! to `/private`). Orbit resolves the roots it is given, so a fixture that
//! compares or registers the spelled path fails there and passes on Linux.

use orbit_common::test_env::{bulk_write_temp_dir, short_socket_temp_dir};
use std::path::PathBuf;

/// The broker socket path under a fixture's `global` root, relative to the
/// fixture root. The token stands for a 16-hex run directory, so its length is
/// the length every run directory has.
const BROKER_SOCKET_SUFFIX: &str = "global/state/plugin-broker/0123456789abcdef/broker.sock";

/// A parent short enough for a plugin broker's socket under `<root>/global`.
pub(crate) fn short_root() -> PathBuf {
    physical(short_socket_temp_dir(BROKER_SOCKET_SUFFIX))
}

/// The bulk-write parent: a tmpfs where Linux has one. The default macOS
/// temporary directory is too long for a broker's socket, so it is
/// [`short_root`] there.
pub(crate) fn bulk_root() -> PathBuf {
    if cfg!(target_os = "macos") {
        short_root()
    } else {
        physical(bulk_write_temp_dir())
    }
}

fn physical(dir: PathBuf) -> PathBuf {
    std::fs::canonicalize(&dir).unwrap_or(dir)
}
