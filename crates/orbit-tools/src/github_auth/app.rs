//! Installation credentials stay in the host. Nothing here mutates process-wide auth.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use orbit_common::env::GithubApp;
use orbit_common::fs::io::{
    atomic_write_private_text_no_follow, create_private_dir_chain, with_exclusive_file_lock,
};
use orbit_common::security::operator_env::read_secret_file;
use orbit_common::security::redaction::register_process_secret;
use orbit_common::{Env, OrbitError, PrivateVcsFailure, PrivateVcsFailureClass};
use reqwest::blocking::Client;
use rsa::PrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const SCHEMA: &str = "github.app_token/v1";

const REFRESH_SECONDS: i64 = 600;

const API: &str = "https://api.github.com";

/// Non-secret installation details returned to doctor.
pub struct VerifiedInstallation {
    /// GitHub time minus host time.
    pub clock_offset_seconds: i64,
    /// Installation grants.
    pub permissions: BTreeMap<String, String>,
    /// Scope of the selected repositories.
    pub repository_selection: String,
    /// GitHub App bot login.
    pub bot_login: String,
}

#[derive(Deserialize)]
struct Minted {
    token: String,
    expires_at: DateTime<Utc>,
    permissions: BTreeMap<String, String>,
    repository_selection: String,
}

#[derive(Deserialize)]
struct Identity {
    slug: String,
}

enum Failure {
    Network,
    Rejected(OrbitError),
}

/// The cache record stays private, including its serialization.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Installation {
    schema: String,
    client_id: String,
    installation_id: u64,
    pub(super) token: String,
    expires_at: DateTime<Utc>,
    minted_at: DateTime<Utc>,
    clock_offset_seconds: i64,
    permissions: BTreeMap<String, String>,
    repository_selection: String,
    bot_login: String,
}

impl Installation {
    fn remaining(&self) -> i64 {
        self.expires_at
            .timestamp()
            .saturating_sub(Utc::now().timestamp())
            .saturating_sub(self.clock_offset_seconds)
    }
}

fn credential(reason: impl std::fmt::Display) -> OrbitError {
    auth_error(
        PrivateVcsFailureClass::Credential,
        format!("GitHub App credential refused: {reason}"),
    )
}

fn auth_error(class: PrivateVcsFailureClass, message: String) -> OrbitError {
    OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
        operation: "GitHub App authentication".into(),
        message,
        class,
        read_throttle: None,
    }))
}

fn signed_request(env: &Env, app: &GithubApp) -> Result<String, OrbitError> {
    let path = app
        .private_key
        .to_str()
        .ok_or_else(|| credential("invalid key path"))?;
    let pem = read_secret_file(env, path).map_err(|e| credential(format!("{path}: {e}")))?;
    let key = PrivateKey::from_pkcs1_pem(&pem)
        .or_else(|_| PrivateKey::from_pkcs8_pem(&pem))
        .map_err(|_| credential(format!("{path}: expected an RSA private key")))?;
    let now = Utc::now().timestamp();
    let claims = serde_json::json!({"iss":app.client_id,"iat":now-60,"exp":now+540});
    let body = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = SigningKey::<Sha256>::new(key)
        .try_sign(body.as_bytes())
        .map_err(|_| credential("could not sign the App request"))?;
    let jwt = format!("{body}.{}", URL_SAFE_NO_PAD.encode(signature.to_vec()));
    register_process_secret(&jwt);
    Ok(jwt)
}

fn response<T: serde::de::DeserializeOwned>(
    request: reqwest::blocking::RequestBuilder,
    jwt: &str,
    id: u64,
) -> Result<(T, DateTime<Utc>), Failure> {
    let response = request
        .bearer_auth(jwt)
        .send()
        .map_err(|_| Failure::Network)?;
    let rejected =
        |reason: &str| Failure::Rejected(credential(format!("installation {id}: {reason}")));
    match response.status().as_u16() {
        200 | 201 => (),
        401 => return Err(rejected("check the client ID, key and host clock")),
        404 => return Err(rejected("installation not found or uninstalled")),
        500..=599 => return Err(Failure::Network),
        code => {
            return Err(rejected(&format!(
                "GitHub returned HTTP {code}. Check installation access and suspension"
            )));
        }
    }
    let date = response
        .headers()
        .get(reqwest::header::DATE)
        .and_then(|date| date.to_str().ok())
        .and_then(|date| DateTime::parse_from_rfc2822(date).ok())
        .map(|date| date.with_timezone(&Utc))
        .ok_or_else(|| rejected("missing or invalid server time"))?;
    let data = serde_json::from_reader(response.take(1024 * 1024))
        .map_err(|_| rejected("invalid GitHub response"))?;
    Ok((data, date))
}

fn mint(env: &Env, app: &GithubApp) -> Result<Installation, Failure> {
    let jwt = signed_request(env, app).map_err(Failure::Rejected)?;
    let client = Client::builder()
        .user_agent("orbit-github-app")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Failure::Network)?;
    let id = app.installation_id;
    let (identity, _) = response::<Identity>(client.get(format!("{API}/app")), &jwt, id)?;
    if identity.slug.is_empty()
        || !identity
            .slug
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err(Failure::Rejected(credential("invalid App identity")));
    }
    let (data, date) = response::<Minted>(
        client.post(format!("{API}/app/installations/{id}/access_tokens")),
        &jwt,
        id,
    )?;
    let now = Utc::now();
    if data.token.trim().is_empty()
        || data.token.chars().any(char::is_whitespace)
        || (data.expires_at - date).num_seconds() < REFRESH_SECONDS
    {
        return Err(Failure::Rejected(credential(
            "invalid or short-lived installation token",
        )));
    }
    register_process_secret(&data.token);
    Ok(Installation {
        schema: SCHEMA.into(),
        client_id: app.client_id.clone(),
        installation_id: id,
        token: data.token,
        expires_at: data.expires_at,
        minted_at: now,
        clock_offset_seconds: (date - now).num_seconds(),
        permissions: data.permissions,
        repository_selection: data.repository_selection,
        bot_login: format!("{}[bot]", identity.slug),
    })
}

fn cached(env: &Env, app: &GithubApp, path: &Path) -> Option<Installation> {
    let raw = read_secret_file(env, path.to_str()?).ok()?;
    let record: Installation = serde_json::from_str(&raw).ok()?;
    if record.schema != SCHEMA
        || record.installation_id != app.installation_id
        || record.client_id != app.client_id
        || record.token.is_empty()
        || record.token.chars().any(char::is_whitespace)
        || record.remaining() <= 0
    {
        return None;
    }
    register_process_secret(&record.token);
    Some(record)
}

// Clear only the credential used by the failed request, under the refresh lock.
pub(super) fn invalidate(env: &Env, rejected: &str) -> Result<(), OrbitError> {
    let Some(app) = env.github_app() else {
        return Ok(());
    };
    let dir = create_private_dir_chain(&app.global_dir, Path::new("state/github-app"))
        .map_err(credential)?;
    let path = dir.join(format!("installation-{}.json", app.installation_id));
    with_exclusive_file_lock(&path, "GitHub App token refresh", || {
        if cached(env, app, &path).is_some_and(|entry| entry.token == rejected) {
            atomic_write_private_text_no_follow(&path, "{}")?;
        }
        Ok(())
    })
}

fn acquire(
    env: &Env,
    app: &GithubApp,
    rejected: Option<&str>,
    verify_key: bool,
    issue: impl FnOnce() -> Result<Installation, Failure>,
) -> Result<Installation, OrbitError> {
    let dir = create_private_dir_chain(&app.global_dir, Path::new("state/github-app"))
        .map_err(credential)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir()
            || !orbit_common::security::operator_env::owner_controlled(&meta)
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err(credential("state/github-app must be owner-only"));
        }
    }
    let path = dir.join(format!("installation-{}.json", app.installation_id));
    let fresh = |entry: &Installation| {
        !verify_key
            && entry.remaining() >= REFRESH_SECONDS
            && rejected != Some(entry.token.as_str())
    };
    if let Some(entry) = cached(env, app, &path).filter(fresh) {
        return Ok(entry);
    }
    with_exclusive_file_lock(&path, "GitHub App token refresh", || {
        let previous = cached(env, app, &path);
        if previous
            .as_ref()
            .is_some_and(|entry| rejected == Some(entry.token.as_str()))
        {
            atomic_write_private_text_no_follow(&path, "{}")?;
        }
        if let Some(entry) = previous.as_ref().filter(|entry| fresh(entry)) {
            return Ok(entry.clone());
        }
        let entry = match issue() {
            Ok(entry) => entry,
            Err(Failure::Rejected(error)) => return Err(error),
            Err(Failure::Network) => {
                if let Some(entry) = previous.filter(|entry| {
                    !verify_key && entry.remaining() > 0 && rejected != Some(entry.token.as_str())
                }) {
                    static WARN: std::sync::Once = std::sync::Once::new();
                    WARN.call_once(|| {
                        tracing::warn!(
                            "GitHub App refresh unavailable, using the unexpired cached credential"
                        )
                    });
                    return Ok(entry);
                }
                return Err(auth_error(
                    PrivateVcsFailureClass::Transient,
                    "GitHub App refresh unavailable: transient network failure".into(),
                ));
            }
        };
        let data = serde_json::to_string(&entry)
            .map_err(|_| credential("cannot encode installation record"))?;
        atomic_write_private_text_no_follow(&path, &data)?;
        Ok(entry)
    })
}

/// Operator-requested verification must exercise the configured key even on a warm cache.
pub fn verify(env: &Env) -> Result<VerifiedInstallation, OrbitError> {
    let app = env
        .github_app()
        .ok_or_else(|| credential("no App configured"))?;
    let record = acquire(env, app, None, true, || mint(env, app))?;
    Ok(VerifiedInstallation {
        clock_offset_seconds: record.clock_offset_seconds,
        permissions: record.permissions,
        repository_selection: record.repository_selection,
        bot_login: record.bot_login,
    })
}

/// Resolve an installation only for a workspace configured for App authentication.
pub(super) fn installation(env: &Env, rejected: Option<&str>) -> Result<Installation, OrbitError> {
    let app = env
        .github_app()
        .ok_or_else(|| credential("no App configured"))?;
    acquire(env, app, rejected, false, || mint(env, app))
}

/// Seed a warm installation-token cache for `app`, so a test exercises the
/// paths that follow a minted credential without reaching GitHub.
#[cfg(any(test, feature = "test-support"))]
pub fn seed_installation_cache(app: &GithubApp, token: &str) -> Result<(), OrbitError> {
    let dir = create_private_dir_chain(&app.global_dir, Path::new("state/github-app"))
        .map_err(credential)?;
    let now = Utc::now();
    let record = Installation {
        schema: SCHEMA.into(),
        client_id: app.client_id.clone(),
        installation_id: app.installation_id,
        token: token.into(),
        expires_at: now + chrono::Duration::hours(1),
        minted_at: now,
        clock_offset_seconds: 0,
        permissions: BTreeMap::new(),
        repository_selection: "all".into(),
        bot_login: "orbit-test[bot]".into(),
    };
    let data = serde_json::to_string(&record).map_err(credential)?;
    atomic_write_private_text_no_follow(
        &dir.join(format!("installation-{}.json", app.installation_id)),
        &data,
    )?;
    Ok(())
}
