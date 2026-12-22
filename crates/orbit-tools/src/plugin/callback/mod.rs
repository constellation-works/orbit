//! Host-owned identity for a plugin backend that calls back into Orbit.
//!
//! The child controls its environment and its process tree: it can unset
//! every `ORBIT_*` variable the host stamped, and `setsid` gives it a pid,
//! ppid and pgid that match nothing the host recorded. Identity therefore
//! rides on something the child cannot rewrite and can only *drop*: the host
//! opens the per-call session record it wrote under
//! `{global_root}/state/plugin-callbacks/` and hands the backend that open
//! descriptor at [`PLUGIN_CALLBACK_FD`], close-on-exec cleared. Every
//! descendant inherits it across `fork` and `exec` — `setsid` does not close
//! descriptors — and a later `orbit tool run` or MCP `tools/call` reads the
//! record off the descriptor to learn which session it runs under.
//!
//! A descendant that closes the descriptor is refused when the inherited
//! backend marker, live ancestry, or sandbox identifies it as a plugin child.
//! The marker carries no authority; it keeps a detached unsandboxed child
//! from becoming an ordinary caller merely by dropping its descriptor. A
//! confined backend is also denied the session directory (design
//! `docs/design/plugins/2_design.md` §4.3), so an unreadable directory refuses
//! a missing credential even after the child clears its environment.
//!
//! A child holding a session runs no host-run tool itself: the host hands it
//! a route back to itself beside the credential and answers those calls
//! under the session it minted ([`host_route`]). That is also how the two
//! callbacks that read the decision-channel key store, which no plugin child
//! may read, are answered.
//!
//! **A descriptor is a credential only if the host wrote what is on it.** A
//! backend can open any file it likes on the number, so three things must
//! agree: the descriptor is a regular file, it parses as a current-schema
//! record, and the record's own token names *that inode* inside the session
//! directory. The last check is what makes the credential unforgeable — a
//! plugin may write neither that directory nor any other plugin's record
//! (§4.3), so a file that answers to a name there is one the host wrote.
//!
//! The record carries *authority* as well as identity: the effective tool
//! ceiling the spawning caller had when the host minted it. Knowing which
//! plugin is calling is not enough to decide a callback, because the same
//! plugin is reachable from callers with different allowlists — the
//! intersection is computed per call and the manifest list is not it
//! [ORB-12801].

mod host_route;
mod recheck;
mod resolution;
mod session;
mod storage;

use orbit_common::OrbitError;
use orbit_common::process::ancestry::{
    current_parent_pid, current_process_group, process_start_key,
};
use orbit_types::plugin::PluginProvenance;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};

use crate::upsert_env;

pub(crate) use self::host_route::PLUGIN_HOST_ROUTE_FD;
pub use self::host_route::{
    CallbackHolder, HostRouteCall, HostRouteEntryPoint, HostRouteOutcome, HostRoutedCall,
    answering_host_routed_callback, callback_holder, confined_callback_holder,
    forward_host_routed_callback, is_decision_callback_tool, is_invocation_key,
    recheck_run_binding_on_host_route, report_on_host_route,
};
#[cfg(all(unix, test))]
pub(in crate::plugin) use self::host_route::{
    Exchange, Replies, call_outcome, read_exchange, report_outcome, send_call, send_report,
    with_teardown_grace,
};
pub use self::resolution::*;
pub(crate) use self::session::PLUGIN_CALLBACK_FD;
pub use self::session::*;
pub use self::storage::*;
