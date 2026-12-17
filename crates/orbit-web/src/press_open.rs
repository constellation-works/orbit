//! `orbit web open`: mint a ticket for a dashboard on this host and open it
//! in a browser, or print its URL for a browser somewhere else.

use clap::Args;
use orbit_common::{Env, OrbitError};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use crate::browser_launch;
use crate::connect::DEFAULT_DASHBOARD_PORT;
use crate::press_binding::{self, PressKey};

/// Arguments for `orbit web open`.
#[derive(Args, Clone)]
#[command(about = "Enrol a browser to write on this host's operator dashboard")]
pub struct OpenArgs {
    /// Print the ticket URL instead of opening a browser
    ///
    /// The URL enrols the first browser that opens it, within five minutes.
    #[arg(long)]
    pub no_open: bool,

    /// Write the URL for a trusted host name instead of this host's loopback
    ///
    /// The name must be listed in machine.web.trusted_hosts.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["port", "bind"])]
    pub host: Option<String>,

    /// Loopback port the dashboard listens on.
    #[arg(long, default_value_t = DEFAULT_DASHBOARD_PORT)]
    pub port: u16,

    /// Loopback IP the dashboard listens on: 127.0.0.1 or ::1
    ///
    /// Use the same IP as the `--host` of `orbit web serve`.
    #[arg(long, value_name = "IP", default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    pub bind: IpAddr,

    /// Replace this host's press key first
    ///
    /// Every browser enrolled on this host must enrol again.
    #[arg(long)]
    pub reset: bool,
}

/// What `orbit web open` did.
pub struct OpenReceipt {
    /// The dashboard address the ticket is for, without the ticket.
    pub dashboard: String,
    /// The ticket URL, when `--no-open` asked for it instead of a browser.
    /// Treat it as a credential.
    pub ticket_url: Option<String>,
    /// Whether the press key was replaced.
    pub reset: bool,
}

/// Mint a ticket for a dashboard on this host, and open it in a browser or
/// return its URL.
///
/// The press key always lives in `~/.orbit/run`, whatever `--root` names.
/// `root_override` only chooses the configuration `--host` is checked against.
///
/// # Errors
///
/// Refuses when this host has no press key and `--reset` was not given, when
/// `--host` names no trusted host, when `--root` is given without `--host`,
/// and when the browser launcher cannot start or refuses the launch file.
pub fn open_dashboard(
    args: &OpenArgs,
    root_override: Option<&Path>,
    env: &Env,
) -> Result<OpenReceipt, OrbitError> {
    let dashboard = match &args.host {
        Some(name) => trusted_host_address(env, name, root_override)?,
        None if root_override.is_some() => {
            return Err(OrbitError::InvalidInput(
                "orbit web open reads --root only to check --host; the press key is this host's"
                    .to_string(),
            ));
        }
        None => local_address(args.bind, args.port)?,
    };
    let dir = press_binding::press_dir(env)?;
    let key = if args.reset {
        PressKey::replace(&dir)?
    } else {
        PressKey::load(&dir)?.ok_or_else(|| {
            OrbitError::InvalidInput(
                "this host has no press key yet; start a dashboard with \
                 `orbit web serve --operator` first"
                    .to_string(),
            )
        })?
    };
    let ticket_url = browser_launch::ticket_url(&dashboard, &key.ticket()?);
    if args.no_open {
        return Ok(OpenReceipt {
            dashboard,
            ticket_url: Some(ticket_url),
            reset: args.reset,
        });
    }
    browser_launch::open_ticket_url_checked(&dir, &ticket_url).map_err(|error| {
        OrbitError::Execution(format!(
            "cannot open a browser here ({error}); run `{}` and open the URL it prints",
            no_open_command(args, root_override)
        ))
    })?;
    Ok(OpenReceipt {
        dashboard,
        ticket_url: None,
        reset: args.reset,
    })
}

/// The `--no-open` command that mints a ticket for the dashboard `args`
/// selected, so the remedy for a failed launch reaches that dashboard and not
/// the loopback default.
fn no_open_command(args: &OpenArgs, root_override: Option<&Path>) -> String {
    match &args.host {
        Some(name) => {
            let root = root_override
                .map_or_else(String::new, |root| format!(" --root {}", root.display()));
            format!(
                "orbit web open --no-open --host {}{root}",
                name.to_ascii_lowercase()
            )
        }
        None => format!(
            "orbit web open --no-open --bind {} --port {}",
            args.bind, args.port
        ),
    }
}

/// `http://<ip>:<port>`, with an IPv6 address in brackets: the origin of the
/// socket `orbit web serve --host <ip> --port <port>` binds.
fn local_address(ip: IpAddr, port: u16) -> Result<String, OrbitError> {
    // Only the two listener addresses `orbit web serve` can bind (see
    // `serve::check_bindable_host`): any other 127/8 address would mint a
    // ticket for a URL no dashboard serves.
    if ip != IpAddr::V4(Ipv4Addr::LOCALHOST) && ip != IpAddr::V6(Ipv6Addr::LOCALHOST) {
        return Err(OrbitError::InvalidInput(format!(
            "--bind takes a loopback address (127.0.0.1 or ::1), not {ip}"
        )));
    }
    Ok(format!("http://{}", SocketAddr::new(ip, port)))
}

/// `https://<name>`, when `name` is one of `machine.web.trusted_hosts`.
fn trusted_host_address(
    env: &Env,
    name: &str,
    root_override: Option<&Path>,
) -> Result<String, OrbitError> {
    let name = name.to_ascii_lowercase();
    let global_root = orbit_cmd::registry_runtime::global_root_for(env, root_override)?;
    let web = orbit_config::load_machine_web_settings(&global_root)?;
    if !web.trusted_hosts.contains(&name) {
        return Err(OrbitError::InvalidInput(format!(
            "'{name}' is not a trusted host; list it in machine.web.trusted_hosts first"
        )));
    }
    Ok(format!("https://{name}"))
}
