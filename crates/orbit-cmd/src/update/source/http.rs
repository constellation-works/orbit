use orbit_common::OrbitError;
use orbit_common::observability::logging::format_error_chain;
use orbit_core::app::update::source::{
    MAX_RELEASE_METADATA_BYTES, ReleaseSource, asset_limit, read_bounded, too_large,
};
use std::time::Duration;

use super::unpack;

/// Hosts a release request may be addressed to. Asset downloads redirect from
/// `github.com` to GitHub's object storage; the client's redirect policy keeps
/// those hops on HTTPS too.
const RELEASE_HOSTS: [&str; 2] = ["api.github.com", "github.com"];

/// Most redirects one release request follows, matching reqwest's default.
const MAX_RELEASE_REDIRECTS: usize = 10;

/// GitHub Releases over HTTPS.
#[derive(Debug, Clone)]
pub struct HttpReleaseSource {
    repo: String,
    timeout: Duration,
    #[cfg(all(feature = "test-release-api-base", debug_assertions))]
    test_api_base: Option<String>,
}

impl HttpReleaseSource {
    /// Read releases from `owner/name` on github.com.
    pub fn new(repo: String) -> Self {
        Self {
            repo,
            timeout: Duration::from_secs(120),
            #[cfg(all(feature = "test-release-api-base", debug_assertions))]
            test_api_base: None,
        }
    }

    #[cfg(all(feature = "test-release-api-base", debug_assertions))]
    pub(super) fn with_test_api_base(mut self, test_api_base: Option<String>) -> Self {
        self.test_api_base = test_api_base;
        self
    }

    pub(in crate::update) fn get(
        &self,
        url: &str,
        what: &str,
        limit: u64,
    ) -> Result<Vec<u8>, OrbitError> {
        let response = self
            .client()?
            .get(url)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to download {what} from {url}: {}",
                    format_error_chain(&error)
                ))
            })?;
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err(too_large(what, limit));
        }
        read_bounded(response, what, limit)
    }

    fn client(&self) -> Result<reqwest::blocking::Client, OrbitError> {
        reqwest::blocking::Client::builder()
            .timeout(self.timeout)
            // GitHub's REST API rejects requests without one.
            .user_agent(concat!("orbit-cli/", env!("CARGO_PKG_VERSION")))
            .redirect(https_redirect_policy())
            .build()
            .map_err(|error| {
                OrbitError::Execution(format!("failed to build release HTTP client: {error}"))
            })
    }

    fn latest_release_url(&self) -> Result<reqwest::Url, OrbitError> {
        let path = format!("repos/{}/releases/latest", self.repo);

        // This seam exists only in the CLI test build, where it serves a local
        // loopback fixture. Keeping it behind both a dev-only feature and
        // debug_assertions means neither release builds nor user configuration
        // can redirect release metadata requests.
        #[cfg(all(feature = "test-release-api-base", debug_assertions))]
        if let Some(base) = &self.test_api_base {
            return test_release_api_url(base, &path);
        }

        validated_release_url(&format!("https://api.github.com/{path}"))
    }
}

impl ReleaseSource for HttpReleaseSource {
    fn unpack(&self, archive: &[u8], asset: &str) -> Result<Vec<u8>, OrbitError> {
        unpack::extract_release_executable(archive, asset)
    }

    fn describe(&self) -> String {
        format!("https://github.com/{}/releases", self.repo)
    }

    fn latest_version(&self) -> Result<String, OrbitError> {
        let url = self.latest_release_url()?;
        let body = self.get(
            url.as_str(),
            "the latest release metadata",
            MAX_RELEASE_METADATA_BYTES,
        )?;
        let document: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
            OrbitError::Execution(format!("latest release metadata is not JSON: {error}"))
        })?;
        let tag = document
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                OrbitError::Execution(
                    "latest release metadata has no `tag_name`; cannot resolve the newest version"
                        .to_string(),
                )
            })?;
        Ok(tag.trim_start_matches('v').to_string())
    }

    fn fetch(&self, version: &str, asset: &str) -> Result<Vec<u8>, OrbitError> {
        let url = validated_release_url(&format!(
            "https://github.com/{}/releases/download/v{version}/{asset}",
            self.repo
        ))?;
        self.get(url.as_str(), asset, asset_limit(asset))
    }
}

/// Parse a release request URL, requiring HTTPS to a GitHub release host.
///
/// Release metadata and artifacts never travel in cleartext. The configured
/// repository name only ever lands in the path, so this also pins the host.
/// Code scanning treats the returned URL as a cleartext-transmission barrier
/// (`.github/codeql/extensions/orbit-rust-release-transport`).
pub(in crate::update) fn validated_release_url(url: &str) -> Result<reqwest::Url, OrbitError> {
    let parsed = reqwest::Url::parse(url).map_err(|error| {
        OrbitError::InvalidInput(format!("release URL '{url}' is not a URL: {error}"))
    })?;
    let host_allowed = parsed
        .host_str()
        .is_some_and(|host| RELEASE_HOSTS.contains(&host));
    if parsed.scheme() != "https" || !host_allowed {
        return Err(OrbitError::InvalidInput(format!(
            "release URL '{url}' must be https:// on {}",
            RELEASE_HOSTS.join(" or ")
        )));
    }
    Ok(parsed)
}

/// Follow redirects only while they stay on HTTPS.
fn https_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.url().scheme() != "https" {
            let refused = format!("refusing a non-HTTPS release redirect to {}", attempt.url());
            attempt.error(refused)
        } else if attempt.previous().len() >= MAX_RELEASE_REDIRECTS {
            attempt.error("too many release redirects")
        } else {
            attempt.follow()
        }
    })
}

/// Validate the loopback-only endpoint used by the CLI process-test feature.
#[cfg(all(feature = "test-release-api-base", debug_assertions))]
fn test_release_api_url(base: &str, path: &str) -> Result<reqwest::Url, OrbitError> {
    let parsed = reqwest::Url::parse(base).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "test release API base '{base}' is not a URL: {error}"
        ))
    })?;
    let loopback_ip = parsed
        .host_str()
        .and_then(|host| host.parse::<std::net::IpAddr>().ok())
        .is_some_and(|address| address.is_loopback());
    if parsed.scheme() != "http"
        || !loopback_ip
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(OrbitError::InvalidInput(
            "test release API base must be an HTTP loopback origin".to_string(),
        ));
    }
    parsed.join(path).map_err(|error| {
        OrbitError::InvalidInput(format!("test release API path is invalid: {error}"))
    })
}
