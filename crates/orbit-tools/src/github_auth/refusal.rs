//! GitHub's credential and permission refusals, typed once from a `gh`
//! diagnostic. Callers branch on [`GithubRefusal`], never on the text.

/// A GitHub refusal that names the host's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubRefusal {
    /// `gh` holds no usable credential: no login or token, or GitHub
    /// rejected the one it sent.
    Credential,
    /// GitHub accepted the credential but it lacks a permission the call
    /// needs.
    Permission,
}

/// The refusal a `gh` diagnostic reports, or `None` for any other failure.
///
/// `Permission`: an HTTP 403 reading "Resource not accessible by integration"
/// or "... by personal access token". `Credential`: `gh` naming no login
/// (`gh auth login`, the `GH_TOKEN` hint, "not logged in"), "Bad credentials"
/// or an HTTP 401. A missing repository or any other 403 is neither.
#[must_use]
pub fn classify_github_refusal(diagnostic: &str) -> Option<GithubRefusal> {
    let text = diagnostic.to_ascii_lowercase();
    if text.contains("resource not accessible by integration")
        || text.contains("resource not accessible by personal access token")
    {
        return Some(GithubRefusal::Permission);
    }
    let credential = [
        "gh auth login",
        "gh_token environment variable",
        "bad credentials",
        "not logged in",
        "http 401",
    ]
    .iter()
    .any(|token| text.contains(token));
    credential.then_some(GithubRefusal::Credential)
}
