//! Press binding: this host's press key, the token an enrolled browser holds
//! and the ticket that enrols one.
//!
//! The key is 32 random bytes, written as hex in `~/.orbit/run/press.key`
//! (mode 0600 in a 0700 directory). Every worker sandbox hides that directory,
//! so a sandboxed run on the same host can mint neither a token nor a ticket.
//! This is an accident guard: a process running unconfined as the operator's
//! OS user can read the key.
//!
//! A press token authenticates its issue time and random id under the press
//! key. It lasts eight hours across server restarts. Replacing the key ends
//! every token immediately. A ticket is a mint time, a nonce and their keyed hash. It
//! trades for a token once, within [`TICKET_LIFETIME_SECS`]; the spent nonces
//! live beside the key so a restart, or a second dashboard on the host, does
//! not accept one again.

use orbit_common::fs::io as private_io;
use orbit_common::security::token::random_hex;
use orbit_common::{EnvSnapshot, OrbitError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The request header an enrolled browser sends its token in. Not a cookie: a
/// browser sends a loopback cookie to every port on the host name.
pub(crate) const PRESS_TOKEN_HEADER: &str = "x-orbit-press-token";

/// The URL fragment a ticket travels in, before the ticket itself.
pub(crate) const TICKET_FRAGMENT_PREFIX: &str = "press-ticket=";

/// How long a ticket stays tradable after it is minted.
pub(crate) const TICKET_LIFETIME_SECS: u64 = 300;

const KEY_FILE: &str = "press.key";

const SPENT_FILE: &str = "press.spent";

const KEY_HEX_LEN: usize = blake3::KEY_LEN * 2;

const TOKEN_ID_BYTES: usize = 16;

const TICKET_NONCE_BYTES: usize = 16;

/// Hex digits of a ticket or token's mint time, a big-endian `u64` of Unix seconds.
const ISSUED_HEX_LEN: usize = 16;

const TOKEN_LIFETIME_SECS: u64 = 8 * 60 * 60;

const TOKEN_CONTEXT: &[u8] = b"orbit press token v2:";

const TICKET_CONTEXT: &[u8] = b"orbit press ticket v1:";

/// This host's press key. No `Debug`: the bytes never reach a log.
pub(crate) struct PressKey([u8; blake3::KEY_LEN]);

impl PressKey {
    /// The key in `dir`, or `None` when no operator dashboard has run on this
    /// host. A key file that is not this user's private regular file is
    /// refused rather than used.
    pub(crate) fn load(dir: &Path) -> Result<Option<Self>, OrbitError> {
        let path = dir.join(KEY_FILE);
        let mut file = match private_io::open_read_only_no_follow(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(key_error(format!("cannot open it: {error}"))),
        };
        check_private_file(&file)?;
        let mut text = String::new();
        // One byte past the key and its newline shows an oversized file.
        (&mut file)
            .take(KEY_HEX_LEN as u64 + 2)
            .read_to_string(&mut text)
            .map_err(|error| key_error(format!("cannot read it: {error}")))?;
        let hex = text.strip_suffix('\n').unwrap_or(&text);
        if !is_lower_hex(hex, KEY_HEX_LEN) {
            return Err(key_error("it does not hold a press key".to_string()));
        }
        let key = blake3::Hash::from_hex(hex)
            .map_err(|_| key_error("it does not hold a press key".to_string()))?;
        Ok(Some(Self(*key.as_bytes())))
    }

    /// The key in `dir`, written first when this host has none. Two servers
    /// starting together agree on one key: the create never overwrites.
    pub(crate) fn load_or_create(dir: &Path) -> Result<Self, OrbitError> {
        prepare_dir(dir)?;
        if let Some(key) = Self::load(dir)? {
            return Ok(key);
        }
        let hex = random_hex(blake3::KEY_LEN)?;
        match private_io::write_new_private_text(&dir.join(KEY_FILE), &format!("{hex}\n")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(key_error(format!("cannot write it: {error}"))),
        }
        Self::load(dir)?.ok_or_else(|| key_error("it disappeared while being written".to_string()))
    }

    /// Replace the key in `dir`, which ends every token and ticket minted
    /// under the old one.
    pub(crate) fn replace(dir: &Path) -> Result<Self, OrbitError> {
        prepare_dir(dir)?;
        let hex = random_hex(blake3::KEY_LEN)?;
        private_io::atomic_write_private_text_no_follow(&dir.join(KEY_FILE), &format!("{hex}\n"))
            .map_err(|error| key_error(format!("cannot replace it: {error}")))?;
        Self::load(dir)?.ok_or_else(|| key_error("it disappeared while being replaced".to_string()))
    }

    /// Mint a ticket now.
    pub(crate) fn ticket(&self) -> Result<String, OrbitError> {
        self.ticket_issued_at(unix_now()?)
    }

    /// Mint a ticket stamped with `issued` Unix seconds.
    pub(crate) fn ticket_issued_at(&self, issued: u64) -> Result<String, OrbitError> {
        let payload = format!("{issued:016x}{}", random_hex(TICKET_NONCE_BYTES)?);
        let mac = self.mac(TICKET_CONTEXT, payload.as_bytes());
        Ok(format!("{payload}.{}", mac.to_hex()))
    }

    /// Mint a token whose lifetime starts at the ticket exchange.
    pub(crate) fn token_issued_at(&self, issued: u64) -> Result<String, OrbitError> {
        let payload = format!("{issued:016x}{}", random_hex(TOKEN_ID_BYTES)?);
        let mac = self.mac(TOKEN_CONTEXT, payload.as_bytes());
        Ok(format!("{payload}.{}", mac.to_hex()))
    }

    /// Whether this key minted the token within its lifetime.
    pub(crate) fn admits_token(&self, token: &str) -> bool {
        unix_now().is_ok_and(|now| self.admits_token_at(token, now))
    }

    /// Trade `ticket` for a token: `None` when the ticket is malformed, was
    /// minted under another key, is older than its lifetime, carries a time
    /// ahead of this host's clock, or was already traded on this host.
    pub(crate) fn trade(&self, dir: &Path, ticket: &str) -> Result<Option<String>, OrbitError> {
        let Some((payload, mac)) = ticket.split_once('.') else {
            return Ok(None);
        };
        if !is_lower_hex(payload, ISSUED_HEX_LEN + TICKET_NONCE_BYTES * 2)
            || !self.mac_matches(TICKET_CONTEXT, payload, mac)
        {
            return Ok(None);
        }
        let (issued, nonce) = payload.split_at(ISSUED_HEX_LEN);
        let Ok(issued) = u64::from_str_radix(issued, 16) else {
            return Ok(None);
        };
        let now = unix_now()?;
        // The ticket was minted on this host, so a later mint time than now
        // is a clock that moved back, not skew between two machines.
        if issued > now || now - issued >= TICKET_LIFETIME_SECS {
            return Ok(None);
        }
        if !spend(dir, nonce, issued + TICKET_LIFETIME_SECS, now)? {
            return Ok(None);
        }
        self.token_issued_at(now).map(Some)
    }

    fn admits_token_at(&self, token: &str, now: u64) -> bool {
        let Some((id, mac)) = token.split_once('.') else {
            return false;
        };
        if !is_lower_hex(id, ISSUED_HEX_LEN + TOKEN_ID_BYTES * 2)
            || !self.mac_matches(TOKEN_CONTEXT, id, mac)
        {
            return false;
        }
        u64::from_str_radix(&id[..ISSUED_HEX_LEN], 16)
            .is_ok_and(|issued| issued <= now && now - issued < TOKEN_LIFETIME_SECS)
    }

    fn mac(&self, context: &[u8], payload: &[u8]) -> blake3::Hash {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        hasher.update(context);
        hasher.update(payload);
        hasher.finalize()
    }

    /// `blake3::Hash` equality is constant-time.
    fn mac_matches(&self, context: &[u8], payload: &str, mac: &str) -> bool {
        is_lower_hex(mac, blake3::OUT_LEN * 2)
            && blake3::Hash::from_hex(mac)
                .is_ok_and(|mac| mac == self.mac(context, payload.as_bytes()))
    }
}

/// `~/.orbit/run`, where the press key lives. It belongs to the machine, so it
/// does not follow `--root`, and it is the directory every sandbox hides.
pub(crate) fn press_dir(env: &EnvSnapshot) -> Result<PathBuf, OrbitError> {
    Ok(orbit_common::fs::path::global_orbit_dir(env)?.join("run"))
}

/// The ticket in a ticket URL's fragment, when `fragment` carries a
/// well-formed one.
pub(crate) fn ticket_in_fragment(fragment: &str) -> Option<&str> {
    let ticket = fragment.strip_prefix(TICKET_FRAGMENT_PREFIX)?;
    let (payload, mac) = ticket.split_once('.')?;
    (is_lower_hex(payload, ISSUED_HEX_LEN + TICKET_NONCE_BYTES * 2)
        && is_lower_hex(mac, blake3::OUT_LEN * 2))
    .then_some(ticket)
}

/// Create `dir` owner-only, and tighten one that already exists with wider
/// modes. A directory that is a symlink or another user's is refused.
pub(crate) fn prepare_dir(dir: &Path) -> Result<(), OrbitError> {
    private_io::create_private_dir_all(dir)
        .map_err(|error| key_error(format!("cannot create {}: {error}", dir.display())))?;
    let metadata = std::fs::symlink_metadata(dir)
        .map_err(|error| key_error(format!("cannot inspect {}: {error}", dir.display())))?;
    if !metadata.is_dir() {
        return Err(key_error(format!("{} is not a directory", dir.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: `geteuid` only reads the calling process's credentials.
        let owner = unsafe { libc::geteuid() };
        if metadata.uid() != owner {
            return Err(key_error(format!(
                "{} belongs to another user",
                dir.display()
            )));
        }
        if metadata.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(
                |error| key_error(format!("cannot make {} owner-only: {error}", dir.display())),
            )?;
            tracing::warn!(
                directory = %dir.display(),
                "the press key directory was readable by other users; it is owner-only now"
            );
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err(key_error(
            "it needs Unix owner-only file permissions".to_string(),
        ))
    }
}

/// Refuse a key file that is not this user's regular file with no group or
/// other access.
fn check_private_file(file: &std::fs::File) -> Result<(), OrbitError> {
    let metadata = file
        .metadata()
        .map_err(|error| key_error(format!("cannot inspect it: {error}")))?;
    if !metadata.is_file() {
        return Err(key_error("it is not a regular file".to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` only reads the calling process's credentials.
        let owner = unsafe { libc::geteuid() };
        if metadata.uid() != owner || metadata.mode() & 0o077 != 0 {
            return Err(key_error(
                "it must belong to this user with mode 0600".to_string(),
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err(key_error(
            "it needs Unix owner-only file permissions".to_string(),
        ))
    }
}

/// Record `nonce` as spent until `expires`; `false` when it already is. The
/// ledger drops entries whose ticket has expired, since the mint time already
/// refuses those.
fn spend(dir: &Path, nonce: &str, expires: u64, now: u64) -> Result<bool, OrbitError> {
    let path = dir.join(SPENT_FILE);
    private_io::with_exclusive_file_lock(&path, "press ticket ledger", || {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(ledger_error(&path, &error.to_string())),
        };
        let mut live = Vec::new();
        for line in text.lines() {
            let entry = line.split_once(' ').and_then(|(spent, until)| {
                let until = until.parse::<u64>().ok()?;
                is_lower_hex(spent, TICKET_NONCE_BYTES * 2).then_some((spent, until))
            });
            let Some((spent, until)) = entry else {
                return Err(ledger_error(&path, "it holds a line that is not an entry"));
            };
            if until <= now {
                continue;
            }
            if spent == nonce {
                return Ok(false);
            }
            live.push(line);
        }
        let entry = format!("{nonce} {expires}");
        live.push(&entry);
        let mut ledger = live.join("\n");
        ledger.push('\n');
        private_io::atomic_write_private_text_no_follow(&path, &ledger)
            .map_err(|error| ledger_error(&path, &error.to_string()))?;
        Ok(true)
    })
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn unix_now() -> Result<u64, OrbitError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| OrbitError::Execution("the system clock is before 1970".to_string()))
}

fn key_error(detail: String) -> OrbitError {
    OrbitError::PolicyDenied(format!("press key: {detail}"))
}

fn ledger_error(path: &Path, detail: &str) -> OrbitError {
    OrbitError::Io(format!(
        "press ticket ledger {}: {detail}; no ticket is traded until it is readable",
        path.display()
    ))
}
