//! How a dashboard URL reaches a browser.
//!
//! A ticket is a credential for five minutes, so it is never an argument of a
//! process: other users and sandboxed runs on the host can list those. The
//! desktop's opener is handed a private file in the press directory that
//! redirects to the ticket URL.

use orbit_common::OrbitError;
use orbit_common::fs::io as private_io;
use orbit_common::security::token::random_hex;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Child;
use std::time::{Duration, SystemTime};

use crate::press_binding::{self, PressKey, TICKET_FRAGMENT_PREFIX, TICKET_LIFETIME_SECS};

const LAUNCH_FILE_PREFIX: &str = "press-launch-";

const LAUNCH_FILE_SUFFIX: &str = ".html";

/// Open `url` in a browser. Never pass a ticket URL: see [`open_ticket_url`].
pub(crate) fn open_browser(url: &str) {
    let _ = spawn_opener(OsStr::new(url));
}

/// Open `dashboard` in a browser with a fresh ticket from the key in `dir`.
/// The dashboard still opens, without a ticket, when one cannot be minted or
/// handed over privately.
pub(crate) fn open_with_ticket(dir: Option<&Path>, dashboard: &str) {
    let Some(dir) = dir else {
        open_browser(dashboard);
        return;
    };
    let opened = PressKey::load_or_create(dir)
        .and_then(|key| key.ticket())
        .and_then(|ticket| open_ticket_url(dir, &ticket_url(dashboard, &ticket)));
    if let Err(error) = opened {
        tracing::warn!(%error, "opening the dashboard without a press ticket");
        open_browser(dashboard);
    }
}

/// Open the ticket URL `url` in a browser through a private launch file in
/// `dir`, so the ticket is in no process's arguments. Returns once the opener
/// has started; see [`open_ticket_url_checked`] for a refusal.
pub(crate) fn open_ticket_url(dir: &Path, url: &str) -> Result<(), OrbitError> {
    start_ticket_opener(dir, url).map(|_| ())
}

/// [`open_ticket_url`], and an error when the opener refuses the launch file:
/// it exits with failure within a short wait (see `await_refusal`).
pub(crate) fn open_ticket_url_checked(dir: &Path, url: &str) -> Result<(), OrbitError> {
    let mut opener = start_ticket_opener(dir, url)?;
    await_refusal(&mut opener)
}

/// Write the launch file for the ticket URL `url` in `dir`, and start the
/// opener on it.
fn start_ticket_opener(dir: &Path, url: &str) -> Result<Child, OrbitError> {
    // The URL is built from a socket address or a configured host name and a
    // hex ticket. Anything else would need escaping to sit in an attribute.
    let plain = url
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b":/.#=[]-_".contains(&byte));
    if !plain {
        return Err(OrbitError::InvalidInput(
            "the dashboard address holds a character a launch file cannot carry".to_string(),
        ));
    }
    press_binding::prepare_dir(dir)?;
    sweep_launch_files(dir);
    let path = dir.join(format!(
        "{LAUNCH_FILE_PREFIX}{}{LAUNCH_FILE_SUFFIX}",
        random_hex(8)?
    ));
    let page = format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<meta name=\"referrer\" \
         content=\"no-referrer\">\n<meta http-equiv=\"refresh\" content=\"0;url={url}\">\n\
         <title>Orbit</title>\n"
    );
    private_io::write_new_private_text(&path, &page)
        .map_err(|error| OrbitError::Io(format!("press launch file: {error}")))?;
    spawn_opener(path.as_os_str())
        .map_err(|error| OrbitError::Execution(format!("browser launcher: {error}")))
}

/// The URL that enrols a browser at `dashboard` with `ticket`.
pub(crate) fn ticket_url(dashboard: &str, ticket: &str) -> String {
    format!("{dashboard}/#{TICKET_FRAGMENT_PREFIX}{ticket}")
}

/// Hand `target`, a URL or a file, to the desktop's opener. The caller decides
/// whether to wait for it.
fn spawn_opener(target: &OsStr) -> std::io::Result<Child> {
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    #[cfg(windows)]
    let cmd = "explorer";

    std::process::Command::new(cmd)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
}

/// Wait a short while for `opener` to exit. A failing status is a refusal. A
/// refused launch file ends the opener at once, so the wait only delays an
/// opener that stays attached to its browser. One still running at the end
/// has the URL and is left to its browser, unkilled.
#[cfg(not(windows))]
fn await_refusal(opener: &mut Child) -> Result<(), OrbitError> {
    /// How long `orbit web open` waits for the opener to exit.
    const EXIT_WINDOW: Duration = Duration::from_secs(2);
    /// How often that wait checks the opener.
    const POLL: Duration = Duration::from_millis(20);
    let deadline = std::time::Instant::now() + EXIT_WINDOW;
    loop {
        match opener.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(OrbitError::Execution(format!(
                    "browser launcher failed ({status})"
                )));
            }
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(POLL),
            Ok(None) => return Ok(()),
            Err(error) => {
                return Err(OrbitError::Execution(format!("browser launcher: {error}")));
            }
        }
    }
}

/// Windows' `explorer` does not report in its exit status whether it opened
/// the file, so the launch is not checked there.
#[cfg(windows)]
fn await_refusal(_opener: &mut Child) -> Result<(), OrbitError> {
    Ok(())
}

/// Remove launch files whose ticket has expired. Best effort: a leftover file
/// holds only a dead ticket, in a directory no other user or sandbox reads.
fn sweep_launch_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let lifetime = Duration::from_secs(TICKET_LIFETIME_SECS);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(LAUNCH_FILE_PREFIX) || !name.ends_with(LAUNCH_FILE_SUFFIX) {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age >= lifetime);
        if expired {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
