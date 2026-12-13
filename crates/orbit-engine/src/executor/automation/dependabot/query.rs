use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_tools::github_auth::permission::{REQUIRED_PERMISSIONS, RequiredPermission};
use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use orbit_tools::github_cli;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::executor::automation::github_host::{AuthStatus, auth_status, run_gh, run_gh_process};

#[derive(Debug)]
pub(super) enum AlertQuery {
    Alerts(Vec<Value>),
    CapabilityUnavailable(String),
}

pub(super) struct HostDependabotQueries {
    process_env: crate::context::DeliverySettings,
    repo_root: PathBuf,
}

impl HostDependabotQueries {
    pub(super) fn new(process_env: crate::context::DeliverySettings, repo_root: &Path) -> Self {
        Self {
            process_env,
            repo_root: repo_root.to_path_buf(),
        }
    }

    pub(super) fn auth_status(&self) -> AuthStatus {
        auth_status(
            &self.process_env,
            &self.repo_root,
            "GitHub CLI is unavailable on this host: ",
        )
    }

    pub(super) fn repo_view(&self, repo: Option<&str>) -> Result<Value, OrbitError> {
        let input = repo.map_or(Value::Null, |repo| json!({"repo": repo}));
        let request = github_cli::repo_view_request(&input)?;
        let stdout = run_gh(
            &self.process_env,
            &self.repo_root,
            request,
            "gh repo view for Dependabot sweep",
        )?;
        let parsed = github_cli::parse_gh_json(&stdout, "gh repo view")?;
        Ok(github_cli::project_repo_view(&parsed))
    }

    pub(super) fn open_alerts(
        &self,
        repo: Option<&str>,
        limit: u64,
    ) -> Result<AlertQuery, OrbitError> {
        let input = json!({"repo": repo, "limit": limit});
        self.query_alert_family(
            github_cli::dependabot_alerts_request(&input)?,
            "gh api Dependabot alerts",
            github_cli::project_dependabot_alert,
        )
    }

    pub(super) fn open_code_scanning_alerts(
        &self,
        repo: Option<&str>,
        limit: u64,
    ) -> Result<AlertQuery, OrbitError> {
        let input = json!({"repo": repo, "limit": limit});
        self.query_alert_family(
            github_cli::code_scanning_alerts_request(&input)?,
            "gh api Code scanning alerts",
            github_cli::project_code_scanning_alert,
        )
    }

    pub(super) fn open_secret_scanning_alerts(
        &self,
        repo: Option<&str>,
        limit: u64,
    ) -> Result<AlertQuery, OrbitError> {
        let input = json!({"repo": repo, "limit": limit});
        self.query_alert_family(
            github_cli::secret_scanning_alerts_request(&input)?,
            "gh api secret scanning alerts",
            github_cli::project_secret_scanning_alert,
        )
    }

    pub(super) fn secret_scanning_locations(
        &self,
        repo: Option<&str>,
        alert_number: u64,
        limit: u64,
    ) -> Result<Vec<Value>, OrbitError> {
        let input = json!({"repo": repo, "alert_number": alert_number, "limit": limit});
        let request = github_cli::secret_scanning_locations_request(&input)?;
        let stdout = run_gh(
            &self.process_env,
            &self.repo_root,
            request,
            "gh api secret scanning alert locations",
        )?;
        let parsed = github_cli::parse_gh_json(&stdout, "gh api secret scanning alert locations")?;
        let entries = parsed.as_array().ok_or_else(|| {
            OrbitError::Execution(
                "gh api secret scanning alert locations returned a non-array response".to_string(),
            )
        })?;
        Ok(entries
            .iter()
            .map(github_cli::project_secret_location)
            .collect())
    }

    pub(super) fn open_dependabot_pull_requests(
        &self,
        repo: Option<&str>,
        limit: u64,
    ) -> Result<Vec<Value>, OrbitError> {
        let input = json!({"repo": repo, "limit": limit});
        let request = github_cli::dependabot_pull_requests_request(&input)?;
        let stdout = run_gh(
            &self.process_env,
            &self.repo_root,
            request,
            "gh pr list for Dependabot sweep",
        )?;
        let parsed = github_cli::parse_gh_json(&stdout, "gh pr list")?;
        let entries = parsed.as_array().ok_or_else(|| {
            OrbitError::Execution(
                "gh pr list for Dependabot sweep returned a non-array response".to_string(),
            )
        })?;
        Ok(entries
            .iter()
            .map(github_cli::project_dependabot_pull_request)
            .collect())
    }

    fn query_alert_family(
        &self,
        request: orbit_exec::ExecRequest,
        family: &str,
        project: fn(&Value) -> Value,
    ) -> Result<AlertQuery, OrbitError> {
        let result = run_gh_process(&self.process_env, &self.repo_root, request)?;
        if !result.success {
            return Ok(AlertQuery::CapabilityUnavailable(classify_alert_failure(
                family,
                &result.stderr,
            )));
        }
        let parsed = github_cli::parse_gh_json(&result.stdout, family)?;
        let entries = parsed.as_array().ok_or_else(|| {
            OrbitError::Execution(format!(
                "{family} returned a non-array response; refusing to report no open alerts"
            ))
        })?;
        Ok(AlertQuery::Alerts(entries.iter().map(project).collect()))
    }
}

/// The capability-unavailable detail for a failed alert read. A credential or
/// permission refusal is typed by `orbit_tools::github_auth::refusal`; any
/// other HTTP 403 on these endpoints is GitHub withholding the security
/// permission too, and a 404 means the feature is off for the repository.
fn classify_alert_failure(family: &str, stderr: &str) -> String {
    let detail = redact_all(stderr.trim());
    let lower = detail.to_ascii_lowercase();
    match classify_github_refusal(&detail) {
        Some(GithubRefusal::Credential) => {
            return format!(
                "GitHub refused the host's credential for {family}; run `gh auth status`: {detail}"
            );
        }
        Some(GithubRefusal::Permission) => return permission_refused(family, &detail),
        None => {}
    }
    if lower.contains("403") {
        return permission_refused(family, &detail);
    }
    if lower.contains("404") {
        return format!(
            "GitHub returned HTTP 404 for {family}; the feature is disabled or unavailable for this repository: {detail}"
        );
    }
    format!("{family} could not be queried; refusing to report zero findings: {detail}")
}

/// A security-alert read GitHub refused for want of a permission. The
/// security sweep's optional rows of the required-permissions table name it.
fn permission_refused(family: &str, detail: &str) -> String {
    let needed = REQUIRED_PERMISSIONS
        .iter()
        .filter(|row| row.optional && row.feature.starts_with("the security sweep"))
        .map(RequiredPermission::label)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "GitHub refused {family} for want of a permission; the host's credential lacks one of {needed}: {detail}"
    )
}
