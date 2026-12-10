//! `orbit-web` — HTTP API, dashboard UI, and remote web connection.
//!
//! This crate isolates the axum-based dashboard (HTML/JS assets + `/api/*`
//! handlers) from orbit-cli so that CLI changes do not force rebuilds of the
//! large dependency subtree (axum, etc). Behavior is identical to the prior
//! in-tree implementation.
//!
//! Public entry points include `ServeArgs` (clap), `serve()` for a
//! caller-supplied runtime (single-workspace mode), and `serve_from_env()`,
//! the entry point for `orbit web serve`, which always serves every registered
//! workspace (global mode; see ORB-10029). [`lease_router`] exposes just the
//! lease API over a [`LeaseBackend`] for servers with their own authentication.
//! [`lease_intake`] is the Unix socket Orbit Web serves to the lease listener
//! user when there is an intake peer user, and the client the listener calls
//! it with. [`lease_listener`] is that listener: the lease routes and
//! `/healthz` behind lease-token authentication, run as the listener user.
//! Path leases are not configurable [ORB-22808], so Orbit Web serves no
//! intake socket and no command starts the listener.
//! All routes, content types, defaults, and graceful shutdown are preserved.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod api;
mod assets;
mod browser_launch;
mod connect;
mod doctor_report;
#[cfg(unix)]
mod forward_socket;
mod health;
mod heap;
mod host_tunnels;
#[cfg(unix)]
mod lease;
mod log_format;
mod parse;
mod permalink;
mod plugin_page;
mod press_binding;
mod press_open;
mod projections;
mod runtime_memo;
mod serve;
mod shutdown;
mod ssh_tunnel;
mod state;

/// Hooks the HTTP fixture tests use to exercise the press gate's refusing
/// mode, which no shipped build can turn on. Only `test-support` builds have
/// them.
#[cfg(feature = "test-support")]
pub mod press_test_support {
    use orbit_common::{Env, OrbitError};

    /// Make the press gate refuse for the rest of this process.
    pub fn enforce_gate() {
        crate::api::enforce_press_gate();
    }

    /// A ticket under this host's press key, stamped `issued` Unix seconds.
    ///
    /// # Errors
    ///
    /// Fails when the home in `env` has no readable press key.
    pub fn ticket_issued_at(env: &Env, issued: u64) -> Result<String, OrbitError> {
        let dir = crate::press_binding::press_dir(env)?;
        crate::press_binding::PressKey::load(&dir)?
            .ok_or_else(|| OrbitError::InvalidInput("no press key".to_string()))?
            .ticket_issued_at(issued)
    }
}

pub use api::leases::{
    LeaseBackend, LeaseBackendResult, LeaseCaller, LeaseCallerToken, LeaseNoticePages, lease_router,
};
pub use connect::{ConnectArgs, connect};
#[cfg(unix)]
pub use lease::{intake as lease_intake, listener as lease_listener};
pub use press_open::{OpenArgs, OpenReceipt, open_dashboard};
pub use serve::{ServeArgs, serve, serve_from_env};

#[cfg(test)]
mod tests;
