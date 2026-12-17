//! Axum HTTP server bootstrap, loopback bind enforcement, middleware, and graceful shutdown.
//!
//! Imports `api`, `assets`, `browser_launch`, `connect`, `health`, `heap`, `lease`,
//! `press_binding`, `shutdown`, `state`, and composition/core crates.

use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use clap::Args;
use orbit_cmd::registry_runtime;
use orbit_common::Env;
use orbit_common::OrbitError;
/// Set on a dashboard exec'd to take over from a replaced image.
use orbit_common::env_vars::ORBIT_DASHBOARD_HANDOVER as HANDOVER_ENV;
use orbit_core::Core;
use orbit_registry::workspace_registry;
use std::future::{Future, IntoFuture};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tower_http::compression::CompressionLayer;

#[cfg(unix)]
use crate::lease_intake;
use crate::{api, assets, browser_launch, health, heap, permalink, press_binding, state};

// Compatibility shims for names serve still calls. Retirement: import `connect`
// and `shutdown` at the call sites, then drop these re-exports.
pub(crate) use crate::connect::DEFAULT_DASHBOARD_PORT;
pub(crate) use crate::shutdown::shutdown_signal;

/// Upper bound on graceful connection drain once shutdown begins (a shutdown
/// signal or a lifecycle boundary such as an Orbit upgrade) — well under
/// `orbit-web.service`'s `TimeoutStopUSec=90s` (see the 2026-09-05 restart
/// incident, ORB-11246: `stop-sigterm` timed out and systemd fell back to
/// SIGKILL). As soon as shutdown begins, `run_server` also tells long-lived
/// streaming handlers (`api::request_shutdown`, e.g. `/api/log/stream`) to close
/// cooperatively, so in practice the drain below finishes almost immediately;
/// this timeout is a deterministic backstop for a connection that doesn't
/// cooperate, so the process still exits on its own instead of relying on
/// systemd's SIGKILL.
const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(10);

/// The former `lease.intake.peer_user` default (unset), fixed when the key
/// was removed [ORB-22808]: the OS user Orbit Web's lease intake socket
/// accepts. With none, Orbit Web serves no intake socket.
const LEASE_INTAKE_PEER_USER: Option<&str> = None;

/// How often the dashboard checks for a replacement or a pending switch.
const LIFECYCLE_INTERVAL: Duration = Duration::from_secs(5);

/// Arguments for `orbit web serve` (and the library entry point).
#[derive(Args, Clone)]
#[command(about = "Run the Orbit dashboard")]
pub struct ServeArgs {
    /// IP to bind to: 127.0.0.1 or ::1.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Port to bind to.
    #[arg(long, default_value_t = DEFAULT_DASHBOARD_PORT)]
    pub port: u16,

    /// Do not attempt to open the dashboard URL in a browser on startup.
    #[arg(long)]
    pub no_open: bool,

    // ORB-10029: source provenance for the global-only dashboard mode.
    /// Deprecated no-op: the dashboard always serves every registered workspace
    ///
    /// Global mode is the only mode now. Kept for existing scripts and
    /// `orbit web connect --global`, which forwards it when spawning a remote
    /// dashboard for compatibility with older binaries.
    #[arg(long)]
    pub global: bool,

    /// Set the browser's workspace hint by name, `ws_*` ID or checkout path
    ///
    /// An unmatched selector clears the hint. Omit to derive the hint from the
    /// current directory. A valid dashboard link or remembered choice takes
    /// precedence when the host owns multiple workspaces.
    #[arg(long, value_name = "SELECTOR")]
    pub workspace: Option<String>,

    /// Grant operator capability for the dashboard's governed controls
    ///
    /// Covers Operations, and the owner's handoff approve/revoke/recover
    /// actions. This flag is the dashboard's only operator grant: the server's
    /// terminal and ORBIT_OPERATOR are ignored. `orbit web connect` passes it
    /// by default.
    #[arg(long)]
    pub operator: bool,
}

/// Boot the dashboard for a single, already-built runtime and block until
/// shutdown (ctrl-c or SIGTERM). Admits loopback Hosts only: the
/// `machine.web.trusted_*` keys apply to [`serve_from_env`]. Single-workspace mode is no longer reachable
/// from `orbit web serve` (see [`serve_from_env`], ORB-10029); this stays for
/// callers that already hold a [`Core`] and want it embedded directly.
/// The supplied workspace is retained for the server's lifetime. Config writes
/// still update its files, but config and plugin changes do not reopen
/// it; the caller controls when to open and serve a new one.
pub fn serve(core: Core, args: ServeArgs, env: &Env) -> Result<(), OrbitError> {
    heap::configure();
    let state = state::DashboardState::single_with_env(Arc::new(core), env.clone());
    state.set_operator_session(args.operator);
    run_server(&args, state, env)
}

/// Boot the dashboard, resolving every registered workspace from the current
/// environment, and block until shutdown.
///
/// Unlike [`serve`], this needs no pre-built runtime, so it works from any
/// directory — the entry point for `orbit web serve` (dispatched before the
/// CLI's eager workspace initialization, which would otherwise fail outside a
/// workspace). Always serves in global mode: every workspace registered in the
/// served registry is selectable via the dropdown, regardless of cwd
/// (`args.global` is accepted but ignored — see [`ServeArgs::global`]).
///
/// `root_override` is the top-level `--root <path>` flag, if given. It means
/// here exactly what it means everywhere else in the CLI: the Orbit data
/// directory to read, so the dashboard serves `<root>/workspaces.json` and
/// nothing from the machine-global registry (ORB-11388). Which workspace the
/// browser opens on is a separate question: `--workspace` only supplies the
/// registry default hint described on `build_state`.
pub fn serve_from_env(
    args: ServeArgs,
    root_override: Option<&Path>,
    env: &Env,
) -> Result<(), OrbitError> {
    heap::configure();
    let trusted = trusted_hosts_from_config(env, root_override)?;
    let state = build_state(root_override, args.workspace.as_deref(), env)?;
    state.set_operator_session(args.operator);
    if trusted.hosts().next().is_some() {
        tracing::info!(
            hosts = %trusted.hosts().collect::<Vec<_>>().join(","),
            logins = trusted.login_count(),
            "dashboard admits trusted hosts with a listed Tailscale-User-Login"
        );
    }
    state.set_remote_access(state::RemoteAccess::from_config(trusted));
    run_server(&args, state, env)
}

/// The trusted-host policy from the global `machine.web.trusted_hosts` and
/// `machine.web.trusted_logins` keys. Hosts without logins refuse startup.
fn trusted_hosts_from_config(
    env: &Env,
    root_override: Option<&Path>,
) -> Result<state::TrustedHosts, OrbitError> {
    let global_root = registry_runtime::global_root_for(env, root_override)?;
    let web = orbit_config::load_machine_web_settings(&global_root)?;
    state::TrustedHosts::new(web.trusted_hosts, web.trusted_logins)
}

/// Resolve dashboard state from the environment: registry-backed global mode
/// over every workspace registered in the served registry (stale-path entries
/// are listed but marked inactive and never built). The registry is
/// `<root>/workspaces.json` for an explicit `--root`, and the machine-global
/// `~/.orbit/workspaces.json` otherwise — the same resolution every other
/// root-aware command performs, via
/// [`orbit_cmd::registry_runtime::global_root_for`]. The servable set is
/// reloaded from that same path when `workspaces.json` mtime or length
/// changes (see [`state::DashboardState::pin`]), so a native `orbit
/// workspace init/remove` or binding change becomes visible on the next
/// request without restarting the server. The registry default is only a hint
/// for the browser. `state::registry::default_workspace_selection` sets it from
/// `workspace_selector` when an explicit `--workspace` was given: an active
/// workspace matched by name or `ws_*` ID, else a path-shaped value matched
/// against eligible roots by longest lexical prefix. A selector that matches
/// nothing sets no hint and does not fall back to the cwd. Without
/// `--workspace`, the hint is the cwd's match (see
/// `state::registry::default_workspace_for_cwd`). `RegistrySource::load` drops
/// the hint when that workspace's runtime binding fails, so the hint can be
/// absent even when a selector matched.
///
/// Without a hint, `/api/workspaces` marks no row `is_default`. With multiple
/// owned rows, the browser tries a valid `?workspace=` link and then the choice
/// remembered for the host, either of which can select All workspaces. Next it
/// tries a live drain on an active owned workspace, the hint if it names an
/// active owned workspace, and the first active owned row in registry order.
/// If none are active, it selects the first owned row in registry order, whose
/// board is unavailable. With exactly one owned row, the browser selects it
/// only if active. See `initWorkspaceSelector` in
/// `crates/orbit-web/assets/dashboard/app.js`.
///
/// The initial load is eager: a malformed registry at startup is fatal, exactly
/// as before this became refreshable. A malformed *refresh* after a good
/// startup retains the last valid snapshot instead (see `refresh`).
pub(crate) fn build_state(
    root_override: Option<&Path>,
    workspace_selector: Option<&str>,
    env: &Env,
) -> Result<state::DashboardState, OrbitError> {
    let global_root = registry_runtime::global_root_for(env, root_override)?;
    let registry_path = workspace_registry::registry_path_for(&global_root);
    let cwd = std::env::current_dir().ok();
    let source = state::RegistrySource::new(
        registry_path,
        workspace_selector.map(ToOwned::to_owned),
        cwd,
    );
    state::DashboardState::from_registry(global_root, source, env.clone())
}

/// `/healthz` with the same Host/Origin and nosniff layers as `/api`, under
/// `state`'s trusted-host policy.
///
/// The detailed form returns workspace names and the log-sink path, so it
/// must not skip the DNS-rebinding Host gate that `/api` already has
/// (ORB-12531). The dashboard shell and assets take the Host, supplied
/// Origin, and trusted-host Fetch Metadata checks in [`build_app`].
pub(crate) fn health_router(state: &state::DashboardState) -> Router<state::DashboardState> {
    Router::new()
        .route("/healthz", get(health::healthz))
        .layer(middleware::from_fn_with_state(
            state.remote_access(),
            api::require_localhost_origin,
        ))
        // Outer so Host/Origin 403s and handler bodies both carry nosniff.
        .layer(middleware::map_response(api::nosniff_json_responses))
}

/// The complete dashboard app: embedded assets, the `/t/<id>` and `/r/<id>`
/// permalinks, `/healthz` and `/api`, all behind [`security_headers`]. The
/// embedded assets require an admitted Host (loopback, or a trusted host with
/// a listed Tailscale login) and validate a supplied Origin (STD-05
/// §§R16–R17). Trusted hosts also enforce Fetch Metadata on the shell, assets
/// and permalinks.
pub(crate) fn build_app(state: state::DashboardState) -> Result<Router, OrbitError> {
    Ok(assets::dashboard_file_router()?
        .merge(permalink::router())
        .layer(middleware::from_fn_with_state(
            state.remote_access(),
            api::require_localhost_host,
        ))
        .merge(health_router(&state))
        .nest("/api", api::router(state.clone()))
        // Stream JSON through gzip when negotiated. SSE and other media stay
        // untouched; tower-http also preserves already-encoded remote bodies
        // and static assets rather than compressing them a second time.
        .layer(CompressionLayer::new().compress_when(
            |_, _, headers: &axum::http::HeaderMap, _: &axum::http::Extensions| {
                headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(';').next())
                    .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
            },
        ))
        // Outermost, so every response (assets, API, health, 403s, 404s)
        // carries the baseline headers.
        .layer(middleware::map_response(security_headers))
        .with_state(state))
}

/// Baseline hardening headers for every response. A handler that already set
/// one of these keeps its own value (for instance a stricter per-route CSP is
/// untouched; this layer only fills gaps).
pub(crate) async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Build the axum app and block on the tokio runtime until graceful shutdown.
fn run_server(args: &ServeArgs, state: state::DashboardState, env: &Env) -> Result<(), OrbitError> {
    check_bindable_host(args.host, args.port)?;
    #[cfg(unix)]
    let write_socket = if state.operator_session() {
        match crate::forward_socket::bind(env) {
            Ok((listener, directory, path)) => {
                state.set_write_socket(path);
                Some((listener, directory))
            }
            Err(error) => {
                tracing::warn!(%error, "private dashboard forwarding is unavailable");
                None
            }
        }
    } else {
        None
    };
    // An operator dashboard checks writes for a press token, so this host
    // needs its press key. Without one the dashboard still serves.
    let press_dir = if state.operator_session() {
        match press_binding::press_dir(env)
            .and_then(|dir| press_binding::PressKey::load_or_create(&dir).map(|_| dir))
        {
            Ok(dir) => {
                state.set_press_dir(dir.clone());
                Some(dir)
            }
            Err(error) => {
                tracing::warn!(%error, "no browser can be enrolled for writes on this dashboard");
                None
            }
        }
    } else {
        None
    };
    // Before the TCP bind, so a refused intake peer user stops startup.
    let mut lease_intake = bind_lease_intake(state.global_root())?;
    let intake_state = state.clone();

    let addr = SocketAddr::new(args.host, args.port);
    // A dashboard that took over from a replaced image already has its tab.
    let no_open = args.no_open || env.orbit_dashboard_handover().is_some();
    let handover = Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
    let handover_target = Arc::clone(&handover);
    let host_tunnels = Arc::clone(state.host_tunnels());
    let close_host_streams = Arc::clone(&host_tunnels);
    #[cfg(unix)]
    let mut write_shutdown = host_tunnels.closing();
    let remote_access = state.remote_access();
    let app = build_app(state)?;
    let lifecycle_env = env.clone();

    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| OrbitError::Execution(format!("tokio runtime: {e}")))?;

    let intake_socket = lease_intake.as_mut();
    let serve_result = tokio_runtime.block_on(async move {
        // On Unix, register before binding or announcing readiness. Axum spawns
        // its shutdown future separately: a health request can otherwise finish
        // before that future is polled and SIGTERM still has its default action.
        let signal = shutdown_signal()?;
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| OrbitError::Io(format!("bind {addr}: {e}")))?;
        // `--port 0` asks the OS for a free port, so report the address that
        // was actually bound rather than the one requested.
        let bound = listener.local_addr().unwrap_or(addr);
        remote_access.set_bound_addr(bound);
        let url = format!("http://{bound}");

        #[allow(clippy::print_stdout)]
        {
            println!("Dashboard listening on {url}");
        }

        if !no_open {
            browser_launch::open_with_ticket(press_dir.as_deref(), &url);
        }

        #[cfg(unix)]
        let intake_task = match intake_socket {
            Some(socket) => {
                let accept = socket.serve(intake_state, lease_intake::IntakeLimits::default())?;
                #[allow(
                    clippy::print_stdout,
                    reason = "the operator reads the lease intake socket path from stdout when the server binds it"
                )]
                {
                    println!(
                        "Lease intake socket listening on {}",
                        socket.path().display()
                    );
                }
                Some(tokio::spawn(accept))
            }
            None => None,
        };
        #[cfg(not(unix))]
        let _ = (intake_socket, intake_state);

        // Shared with `drain_with_grace_period` below: the grace-period timer
        // must not start until shutdown is actually requested, so the signal
        // handler notifies it rather than the drain deadline starting
        // unconditionally when serving starts (see ORB-11255). `notify_one`
        // (not `notify_waiters`) is required here: `drain` (polled as part of
        // the `select!` in `drain_with_grace_period`) can resolve this signal
        // and reach this call before `grace_elapsed`'s `notified().await` has
        // ever been polled for the first time -- `notify_waiters` only wakes
        // *already-registered* waiters and would silently drop that
        // notification, leaving the grace timer never started. `notify_one`
        // stores a permit for exactly this case: a `notified().await` that
        // starts after the notify already fired consumes it immediately.
        // There is exactly one waiter (`grace_elapsed`), so `notify_one` is
        // sufficient.
        let shutdown_notify = Arc::new(Notify::new());
        let notify_on_signal = Arc::clone(&shutdown_notify);
        let shutdown = async move {
            tokio::select! {
                () = signal => {}
                target = lifecycle_boundary(lifecycle_env) => {
                    if let Ok(mut slot) = handover_target.lock() {
                        *slot = target;
                    }
                }
            }
            // Ask cooperating long-lived connections (the `/api/log/stream`
            // SSE handler, and streams forwarded from another host) to close
            // now, before the bounded drain deadline below is reached. New
            // host tunnels are refused from here on.
            api::request_shutdown();
            close_host_streams.begin_shutdown();
            notify_on_signal.notify_one();
        };
        let app = heap::trim_after_requests(app);
        #[cfg(unix)]
        let private_app = app.clone().layer(axum::Extension(api::AuthenticatedForward));
        #[cfg(unix)]
        let private = async move {
            let Some((listener, _directory)) = write_socket else {
                return Ok(());
            };
            let listener = tokio::net::UnixListener::from_std(listener)?;
            axum::serve(crate::forward_socket::OwnerListener(listener), private_app)
                .with_graceful_shutdown(async move {
                    let _ = write_shutdown.wait_for(|closing| *closing).await;
                })
                .await
        };
        let drain = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .into_future();

        #[cfg(unix)]
        let drain = async { tokio::try_join!(drain, private).map(|_| ()) };

        let drained = drain_with_grace_period(drain, shutdown_notify, SHUTDOWN_GRACE_PERIOD).await;
        #[cfg(unix)]
        if let Some(task) = intake_task {
            task.abort();
        }
        drained
    });
    // Removes the socket file before a handover exec binds it again.
    drop(lease_intake);
    // Both exits below — returning, and the handover exec, which keeps this
    // process's children running unreaped under the new image — need every
    // host tunnel child stopped first. Requests have drained, so none is in use.
    host_tunnels.shutdown_all();
    teardown_runtime(tokio_runtime);
    serve_result?;
    let target = handover.lock().ok().and_then(|mut slot| slot.take());
    if let Some(executable) = target {
        // In-flight requests have drained and the listener is closed; the
        // replacement binds the same address.
        let args = std::env::args_os().skip(1).collect::<Vec<_>>();
        return Err(orbit_common::fs::generation::reexec(
            &executable,
            &args,
            &[(HANDOVER_ENV, std::ffi::OsStr::new("1"))],
        ));
    }
    Ok(())
}

/// Bind the lease intake socket when there is an intake peer user; `None`
/// when there is none.
#[cfg(unix)]
fn bind_lease_intake(
    global_root: &Path,
) -> Result<Option<lease_intake::LeaseIntakeSocket>, OrbitError> {
    let Some(peer_user) = LEASE_INTAKE_PEER_USER else {
        return Ok(None);
    };
    lease_intake::LeaseIntakeSocket::bind(global_root, peer_user).map(Some)
}

#[cfg(not(unix))]
fn bind_lease_intake(_global_root: &Path) -> Result<Option<()>, OrbitError> {
    match LEASE_INTAKE_PEER_USER {
        Some(_) => Err(OrbitError::InvalidInput(
            "a lease intake peer user needs a Unix host: the lease intake socket checks its \
             peer's user through the kernel"
                .to_string(),
        )),
        None => Ok(None),
    }
}

/// Stop the runtime without waiting for in-flight blocking tasks to finish.
///
/// The server's connection drain is already bounded by
/// [`SHUTDOWN_GRACE_PERIOD`]. Awaiting `Runtime`'s destructor afterward would
/// reintroduce an unbounded wait when a `spawn_blocking` closure is stuck.
pub(crate) fn teardown_runtime(runtime: tokio::runtime::Runtime) {
    runtime.shutdown_background();
}

/// Resolve when this dashboard should stop serving: with the installed
/// executable to hand over to when a newer one replaced it, or `None` to
/// exit so a pending breaking upgrade can proceed (a supervisor restarts it
/// under the new binary).
async fn lifecycle_boundary(env: Env) -> Option<std::path::PathBuf> {
    use orbit_common::fs::generation;
    let mut interval = tokio::time::interval(LIFECYCLE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let env = env.clone();
        let decision = tokio::task::spawn_blocking(move || {
            generation::process_participation()?;
            if let Some(executable) = generation::handover_target(&env, None) {
                return Some(Some(executable));
            }
            generation::pending_switch_for_this_process().map(|_| None)
        })
        .await
        .ok()
        .flatten();
        if let Some(decision) = decision {
            match &decision {
                Some(executable) => tracing::info!(
                    executable = %executable.display(),
                    "the dashboard's executable was replaced; handing over once requests drain"
                ),
                None => tracing::info!("yielding the dashboard to a pending Orbit upgrade"),
            }
            return decision;
        }
    }
}

/// Race a server-drain future against a grace-period timeout that only
/// starts counting down once `shutdown_notify` fires. Returns `drain`'s
/// result if it finishes first (normal completion of graceful shutdown, or a
/// serve error). Otherwise, once `grace_period` elapses after shutdown was
/// signaled, logs a warning and returns `Ok(())` so the process exits without
/// waiting further for connections that never close on their own.
///
/// Critically, `grace_elapsed` cannot resolve before `shutdown_notify` fires:
/// this is what stops a healthy, unsignaled server from being torn down after
/// `grace_period` elapses (ORB-11255 -- the prior `tokio::time::timeout`
/// wrapped the whole drain and started counting down when serving began, not
/// when shutdown was requested).
///
/// Callers must signal `shutdown_notify` with [`Notify::notify_one`], not
/// `notify_waiters`: `drain` is polled as part of the `select!` below and may
/// resolve the signal and notify before `grace_elapsed`'s `notified().await`
/// is ever polled for the first time. `notify_one` stores a permit for that
/// case; `notify_waiters` would silently drop the notification and leave the
/// grace timer never started.
pub(crate) async fn drain_with_grace_period(
    drain: impl Future<Output = std::io::Result<()>>,
    shutdown_notify: Arc<Notify>,
    grace_period: Duration,
) -> Result<(), OrbitError> {
    let grace_elapsed = async {
        shutdown_notify.notified().await;
        tokio::time::sleep(grace_period).await;
    };

    tokio::select! {
        result = drain => result.map_err(|e| OrbitError::Execution(format!("serve: {e}"))),
        () = grace_elapsed => {
            tracing::warn!(
                grace_period_secs = grace_period.as_secs(),
                "dashboard shutdown grace period elapsed with connections \
                 still open; exiting without waiting further"
            );
            Ok(())
        }
    }
}

/// Reject binds other than the loopback IPs approved by the Host gate:
/// `127.0.0.1` and `::1`. Other loopback addresses would start a dashboard
/// whose announced URL cannot pass the request-level Host check.
///
/// SECURITY (ORB-00360): the dashboard has no authentication of its own.
/// Request-level checks in [`api::require_localhost_origin`] mitigate browser
/// CSRF (`Origin`, ORB-11613) and DNS rebinding (`Host`, ORB-12506), and
/// [`api::require_localhost_host`] applies the Host check and any supplied
/// Origin check to the shell and assets, plus Fetch Metadata on trusted hosts.
/// All inspect client-supplied headers
/// and are trivially spoofable by any non-browser client (curl, a LAN script).
/// They are NOT an access-control boundary. Binding to a non-loopback address
/// would expose the full unauthenticated read/write API to the network, so we
/// refuse. For remote access, bind loopback and front the dashboard with an
/// authenticated tunnel/reverse proxy: `ssh -L`, or Tailscale Serve with the
/// Serve name in `machine.web.trusted_hosts`. That path authenticates through
/// the `Tailscale-User-Login` header Serve sets, which only holds because
/// this bind keeps every other network client out.
pub(crate) fn check_bindable_host(host: IpAddr, port: u16) -> Result<(), OrbitError> {
    if host == IpAddr::V4(Ipv4Addr::LOCALHOST) || host == IpAddr::V6(Ipv6Addr::LOCALHOST) {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "refusing to bind dashboard to unsupported address {host}: only \
         127.0.0.1 and ::1 are approved by the Host check. The \
         dashboard is unauthenticated and the Origin check is not an \
         access-control boundary. Bind a loopback address (127.0.0.1 or ::1) \
         and use an authenticated tunnel/reverse proxy (e.g. \
         `ssh -L {port}:localhost:{port} <host>`) for remote access."
    )))
}
