use serde_json::Value;
use std::borrow::Cow;
use std::ops::Deref;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::error::{redact_json_with, redact_json_with_response_keys};
use crate::env_vars;

const REDACTED_ENV_VALUE: &str = "[REDACTED_ENV]";

/// How long a registered credential stays covered.
const ISSUED_SECRET_TTL: Duration = Duration::from_secs(7200);

/// Most registered value forms kept at once; the oldest give way first.
const ISSUED_SECRET_CAPACITY: usize = 256;

static ISSUED: RwLock<IssuedSecrets> = RwLock::new(IssuedSecrets::new());

static PROCESS_REDACTION: OnceLock<ProcessRedaction> = OnceLock::new();

// Keep previous credentials through rotation: outstanding output can arrive
// after a new child starts. Readers take a snapshot before formatting.
static VALUES: std::sync::LazyLock<RwLock<Arc<Vec<String>>>> =
    std::sync::LazyLock::new(|| RwLock::new(Arc::default()));

struct ProcessRedaction {
    home: Option<String>,
}

/// Sensitive values in match order (longest first), cheap to hold.
enum SensitiveValues {
    Process(Arc<Vec<String>>),
    Shared(Arc<[String]>),
    Owned(Vec<String>),
}

impl Deref for SensitiveValues {
    type Target = [String];

    fn deref(&self) -> &[String] {
        match self {
            Self::Process(values) => values,
            Self::Shared(values) => values,
            Self::Owned(values) => values,
        }
    }
}

struct MergedValues {
    /// Address and length of the process values this was merged with.
    base: (usize, usize),
    values: Arc<[String]>,
}

/// Registered short-lived credentials, oldest first.
struct IssuedSecrets {
    entries: Vec<(Instant, String)>,
    /// Process values plus `entries`, longest first, reused until either changes.
    merged: Option<MergedValues>,
}

impl IssuedSecrets {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            merged: None,
        }
    }

    fn has_expired(&self, now: Instant) -> bool {
        self.entries.iter().any(|(at, _)| is_expired(*at, now))
    }

    fn prune(&mut self, now: Instant) {
        let before = self.entries.len();
        self.entries.retain(|(at, _)| !is_expired(*at, now));
        if self.entries.len() != before {
            self.merged = None;
        }
    }

    fn insert(&mut self, value: String, now: Instant) {
        self.entries.retain(|(_, known)| *known != value);
        self.entries.push((now, value));
        let excess = self.entries.len().saturating_sub(ISSUED_SECRET_CAPACITY);
        self.entries.drain(..excess);
        self.merged = None;
    }
}

fn is_expired(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) >= ISSUED_SECRET_TTL
}

/// Cover short-lived credentials issued after the process snapshot was captured.
///
/// Like an env-derived secret, the value and its JSON-string and `Debug`
/// bodies are covered; unlike env-derived secrets, these expire after two
/// hours. At most 256 forms are kept; the oldest go first.
pub fn register_process_secret(value: &str) {
    if value.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut issued = ISSUED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    issued.prune(now);
    for form in sensitive_value_forms(value.to_owned()) {
        issued.insert(form, now);
    }
}

/// Make every registered secret `by` older, so expiry is testable without waiting.
pub(crate) fn age_issued_secrets(by: Duration) {
    let mut issued = ISSUED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (at, _) in &mut issued.entries {
        *at = at.checked_sub(by).unwrap_or(*at);
    }
    issued.merged = None;
}

/// How many registered secret forms are currently held, expired or not.
pub(crate) fn issued_secret_count() -> usize {
    ISSUED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .len()
}

/// Prepare the process redactor from the application's captured environment.
pub fn init_process_redaction(env: &crate::Env) {
    PROCESS_REDACTION.get_or_init(|| {
        extend_values(collect_sensitive_env_values(env));
        ProcessRedaction {
            home: super::error::home_dir_string(env).map(str::to_owned),
        }
    });
}

// ---------------------------------------------------------------------------
// Env-var value scrubbing
// ---------------------------------------------------------------------------

/// Replace occurrences of any known sensitive value (captured startup env-var
/// values, registered child secrets, and live registered process secrets;
/// fixture environments re-read the live env) with `[REDACTED_ENV]`.
///
/// "Sensitive" is matched against the var *name* — anything containing
/// SECRET / TOKEN / PASSWORD / API_KEY / etc. See [`is_sensitive_env_name`].
/// Env-derived values must pass `is_redactable_value`, so values shorter
/// than 4 bytes after trimming, ASCII decimal values under 12 digits, and
/// the small compatibility set of
/// ordinary words are left untouched.
///
/// Each eligible value is also matched in its JSON-string body
/// (`serde_json::to_string` without the surrounding quotes) and its Rust
/// `Debug` body (`format!("{:?}", value)` without the surrounding quotes)
/// when that encoding differs from the raw text. Audit blobs and tracing
/// `?` fields contain those encodings, not the live value.
pub fn redact_sensitive_env_text(raw: &str) -> String {
    let mut redacted = raw.to_string();
    // `redact_all` runs this for every string field of every tracing event, so
    // only a value that actually occurs pays for a `replace` allocation.
    for secret in sensitive_env_values().iter() {
        if redacted.contains(secret.as_str()) {
            redacted = redacted.replace(secret.as_str(), REDACTED_ENV_VALUE);
        }
    }
    redacted
}

/// Replace complete sensitive environment values in `bytes`.
///
/// Returns how many trailing bytes the caller must keep. That suffix is the
/// longest proper prefix of a sensitive value that is also a suffix of the
/// redacted buffer, so a value split across chunks is still replaced once it
/// completes. Complete values are removed first, and the held suffix does not
/// cut through one that was already whole. Invalid UTF-8 is copied through
/// unchanged; only valid segments are matched as text.
pub fn redact_sensitive_env_bytes(bytes: &mut Vec<u8>) -> usize {
    if !bytes.is_empty() {
        redact_complete_env_values(bytes);
    }
    sensitive_value_holdback(bytes)
}

fn redact_complete_env_values(bytes: &mut Vec<u8>) {
    *bytes = redact_utf8_spans(bytes, redact_sensitive_env_text);
}

/// Apply `redact` to each valid UTF-8 span in `bytes`, copying invalid UTF-8
/// byte sequences through unchanged.
pub(super) fn redact_utf8_spans(bytes: &[u8], mut redact: impl FnMut(&str) -> String) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.extend_from_slice(redact(text).as_bytes());
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if let Ok(text) = std::str::from_utf8(&rest[..valid]) {
                    out.extend_from_slice(redact(text).as_bytes());
                } else {
                    out.extend_from_slice(&rest[..valid]);
                }
                let Some(invalid) = err.error_len().filter(|len| *len > 0) else {
                    out.extend_from_slice(&rest[valid..]);
                    break;
                };
                let skip = valid + invalid;
                out.extend_from_slice(&rest[valid..skip]);
                rest = &rest[skip..];
            }
        }
    }
    out
}

/// Longest suffix of `text` that is a proper prefix of a sensitive value.
///
/// `0` when nothing is pending. A full value is not a holdback: callers redact
/// complete values before asking, so a border of a value that already occurred
/// is not reported as if the value were still incomplete.
fn sensitive_value_holdback(text: &[u8]) -> usize {
    let secrets = sensitive_env_values();
    let mut best = 0usize;
    for secret in secrets.iter() {
        best = best.max(proper_prefix_suffix_len(text, secret.as_bytes()));
    }
    best
}

/// Length of the longest proper prefix of `pat` that is a suffix of `text`.
fn proper_prefix_suffix_len(text: &[u8], pat: &[u8]) -> usize {
    if pat.len() < 2 || text.is_empty() {
        return 0;
    }
    let max = pat.len() - 1;
    let window = if text.len() > max {
        &text[text.len() - max..]
    } else {
        text
    };
    let lps = proper_prefix_table(pat);
    let mut state = 0usize;
    for &byte in window {
        while state > 0 && pat[state] != byte {
            state = lps[state - 1];
        }
        if pat[state] == byte {
            state += 1;
            if state == pat.len() {
                state = lps[state - 1];
            }
        }
    }
    state
}

fn proper_prefix_table(pat: &[u8]) -> Vec<usize> {
    let mut table = vec![0usize; pat.len()];
    let mut len = 0usize;
    let mut index = 1usize;
    while index < pat.len() {
        if pat[index] == pat[len] {
            len += 1;
            table[index] = len;
            index += 1;
        } else if len > 0 {
            len = table[len - 1];
        } else {
            table[index] = 0;
            index += 1;
        }
    }
    table
}

/// Redact sensitive values in JSON string values, preserving object keys
/// and non-string scalars. Registered sensitive env values are replaced
/// wherever they occur in a string; non-empty strings under a
/// credential-named key (`authorization`, `api_key`, …), including inside
/// arrays there, are replaced wholesale whether or not they are registered.
pub fn redact_sensitive_env_json(value: Value) -> Value {
    redact_json_with(value, redact_sensitive_env_text)
}

/// [`redact_sensitive_env_json`] for a tool response returned to its caller.
/// Keeps the holder's own `claim_token`, which the claim it names is checked
/// against on later calls; audit rows and logs still mask it.
pub fn redact_sensitive_env_response_json(value: Value) -> Value {
    redact_json_with_response_keys(value, redact_sensitive_env_text)
}

fn collect_sensitive_env_values(env: &crate::Env) -> Vec<String> {
    let mut values = env
        .utf8_vars()
        .filter(|(name, value)| is_sensitive_env_name(name) && is_redactable_value(value))
        .flat_map(|(_, value)| sensitive_value_forms(value.to_owned()))
        .collect::<Vec<_>>();
    // Longest first so a raw value that sits inside its own encoding cannot
    // split that longer match before it is replaced.
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    values
}

/// Live value, plus the JSON-string and Rust `Debug` bodies when they differ.
///
/// `serde_json` and `Debug` turn newlines, quotes, and backslashes into
/// escape sequences. A blob or tracing field serialized before redaction no
/// longer contains the raw value, so those bodies have to be substitutes too.
/// Identical encodings are stored once.
pub(super) fn sensitive_value_forms(value: String) -> Vec<String> {
    let mut forms = Vec::with_capacity(3);
    for encoded in [json_string_body(&value), debug_string_body(&value)]
        .into_iter()
        .flatten()
    {
        if encoded != value && !forms.contains(&encoded) {
            forms.push(encoded);
        }
    }
    forms.push(value);
    forms
}

fn json_string_body(value: &str) -> Option<String> {
    let encoded = serde_json::to_string(value).ok()?;
    quoted_body(&encoded).map(str::to_string)
}

fn debug_string_body(value: &str) -> Option<String> {
    quoted_body(&format!("{value:?}")).map(str::to_string)
}

/// Body of a quoted string encoding. The surrounding quotes are syntax, not
/// part of the value inside a serialized blob or debug field.
fn quoted_body(encoded: &str) -> Option<&str> {
    encoded.strip_prefix('"')?.strip_suffix('"')
}

/// Include late-bound sensitive child values in process output redaction.
pub fn register_child_secrets(child: &[(String, String)]) {
    let values = child
        .iter()
        .filter(|(key, value)| is_sensitive_env_name(key) && is_redactable_value(value))
        .flat_map(|(_, value)| sensitive_value_forms(value.clone()))
        .collect();
    extend_values(values);
}

fn extend_values(values: Vec<String>) {
    if values.is_empty() {
        return;
    }
    let mut current = VALUES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for value in values {
        if !current.contains(&value) {
            let entries = Arc::make_mut(&mut current);
            let index = entries.partition_point(|entry| entry.len() >= value.len());
            entries.insert(index, value);
        }
    }
}

/// Process and child values plus live registered secrets.
///
/// Runs for every string field of every tracing event. Production reuses the
/// process values when no issued secret is live and caches merged values until
/// either set changes. Fixture environments are rebuilt on every call.
fn sensitive_env_values() -> SensitiveValues {
    let process = process_values();
    if let Some(env) = fixture_env() {
        // ScopedEnv fixtures change variables between calls, so nothing is cached.
        let mut base = collect_sensitive_env_values(&env);
        if !process.is_empty() {
            base.extend(process.iter().cloned());
            base.sort_by_key(|value| std::cmp::Reverse(value.len()));
        }
        return match merge_issued(&base, false) {
            Some(values) => SensitiveValues::Shared(values),
            None => SensitiveValues::Owned(base),
        };
    }
    // Values only grow, so a change always changes the cache key's length.
    match merge_issued(&process, true) {
        Some(values) => SensitiveValues::Shared(values),
        None => SensitiveValues::Process(process),
    }
}

/// Startup values and registered child values, longest first. Never expire.
fn process_values() -> Arc<Vec<String>> {
    let _ = process_redaction();
    VALUES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// `base` plus the live registered secrets, longest first; `None` when none are
/// live. Expired registrations are dropped here, not only on the next write.
fn merge_issued(base: &[String], cache: bool) -> Option<Arc<[String]>> {
    let key = (base.as_ptr() as usize, base.len());
    let now = Instant::now();
    {
        let issued = ISSUED
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if issued.entries.is_empty() {
            return None;
        }
        if cache
            && !issued.has_expired(now)
            && let Some(merged) = &issued.merged
            && merged.base == key
        {
            return Some(Arc::clone(&merged.values));
        }
    }
    let mut issued = ISSUED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    issued.prune(now);
    if issued.entries.is_empty() {
        return None;
    }
    let mut values = base.to_vec();
    values.extend(issued.entries.iter().map(|(_, value)| value.clone()));
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let values: Arc<[String]> = values.into();
    if cache {
        issued.merged = Some(MergedValues {
            base: key,
            values: Arc::clone(&values),
        });
    }
    Some(values)
}

pub(super) fn redaction_home() -> Option<Cow<'static, str>> {
    if let Some(env) = fixture_env() {
        return super::error::home_dir_string(&env).map(|home| Cow::Owned(home.to_owned()));
    }
    process_redaction()?.home.as_deref().map(Cow::Borrowed)
}

fn fixture_env() -> Option<crate::Env> {
    // ScopedEnv fixtures deliberately change variables between calls.
    if cfg!(test) || crate::env::scoped_env_active() {
        Some(crate::Env::capture())
    } else {
        None
    }
}

fn process_redaction() -> Option<&'static ProcessRedaction> {
    #[cfg(feature = "test-support")]
    if PROCESS_REDACTION.get().is_none() {
        // Integration harnesses do not run the application's startup.
        init_process_redaction(&crate::Env::capture());
    }
    PROCESS_REDACTION.get()
}

/// Decide whether a sensitive-named env value is eligible for substitution
/// by [`redact_sensitive_env_text`].
///
/// A value is eligible when, after trim, it is at least 4 bytes and is
/// not one of the small compatibility set of ordinary words (`user`, `true`,
/// `false`, `none`, `null`, `root`, `main`, `test`, `prod`, `local`, `auto`).
/// This keeps those known prose/sentinel values readable while allowing
/// all-letter secrets and passphrases from sensitive credential variables to
/// be scrubbed.
/// Pure ASCII decimal values shorter than 12 digits are also excluded. Small
/// counters and session IDs recur inside unrelated hashes, IDs and timestamps;
/// substring substitution of these low-entropy values corrupts structured
/// replies. Twelve or more digits remain eligible, as do mixed credentials.
///
/// Eligible values are still matched with a bare substring replace so
/// embedded tokens in URLs and concatenated log fragments stay scrubbed.
///
/// Pattern-based redaction still independently catches provider-shaped tokens
/// (`ghp_…`, `sk-…`).
pub(crate) fn is_redactable_value(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() >= 4
        && !is_compatibility_ordinary_word(trimmed)
        && !(trimmed.len() < 12 && trimmed.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_compatibility_ordinary_word(value: &str) -> bool {
    [
        "user", "true", "false", "none", "null", "root", "main", "test", "prod", "local", "auto",
    ]
    .into_iter()
    .any(|word| value.eq_ignore_ascii_case(word))
}

/// Match credential names, excluding well-known non-credential session
/// metadata. Other `SESSION` names retain conservative handling for existing
/// callers, including child-environment filtering. Credential words take
/// precedence over the metadata exclusion, so session tokens and keys remain
/// sensitive even in the XDG namespace.
pub fn is_sensitive_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let session_metadata = upper.starts_with("XDG_SESSION_")
        || matches!(
            upper.as_str(),
            env_vars::CLAUDE_CODE_SESSION_ID
                | env_vars::CODEX_SESSION_ID
                | env_vars::DBUS_SESSION_BUS_ADDRESS
                | env_vars::ORBIT_SESSION_ID
                | "SESSION_MANAGER"
                | "TERM_SESSION_ID"
        );
    upper.contains("SECRET")
        || upper.contains("TOKEN")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("PASSCODE")
        || upper.contains("API_KEY")
        || upper.ends_with("_KEY")
        || upper.contains("PRIVATE")
        || upper.contains("CREDENTIAL")
        || upper.contains("COOKIE")
        || (upper.contains("SESSION") && (upper.contains("KEY") || !session_metadata))
        || upper.contains("BEARER")
        || contains_auth_word(&upper)
}

/// True when `upper` (already uppercased) has an AUTH-family credential
/// segment, e.g. `AUTH_TOKEN`, `AUTHORIZATION`, `OAUTH`, or `XAUTH`.
///
/// A bare substring test also matches `GIT_AUTHOR_NAME` / `GIT_AUTHOR_EMAIL`
/// (ordinary git identity vars Orbit itself sets for child processes), which
/// are not credentials. An exact `AUTH` segment would be too narrow and
/// would miss `AUTH*` / `*AUTH` words such as `AUTHORIZATION` or `OAUTH`;
/// only the exact `AUTHOR`, `AUTHORS` and `AUTHORED` segments are excluded.
fn contains_auth_word(upper: &str) -> bool {
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(segment_is_auth_sensitive)
}

fn segment_is_auth_sensitive(segment: &str) -> bool {
    if matches!(segment, "AUTHOR" | "AUTHORS" | "AUTHORED") {
        return false;
    }
    segment.starts_with("AUTH") || segment.ends_with("AUTH")
}
