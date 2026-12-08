//! The GitHub repository permissions Orbit needs, in one table. `orbit
//! doctor` probes each row; the permission failure report names the table.

/// The repository permissions Orbit needs. `doctor` and the permission
/// failure report read this table and nothing else.
pub const REQUIRED_PERMISSIONS: &[RequiredPermission] = &[
    RequiredPermission {
        permission: "metadata",
        level: PermissionLevel::Read,
        feature: "every call; GitHub requires it",
        optional: false,
        probe: Some(""),
    },
    RequiredPermission {
        permission: "contents",
        level: PermissionLevel::Write,
        feature: "pushing task branches and evidence refs, deleting merged heads, reading \
                  files at a ref, task publication",
        optional: false,
        probe: Some("commits?per_page=1"),
    },
    RequiredPermission {
        permission: "pull_requests",
        level: PermissionLevel::Write,
        feature: "opening, editing, labelling, updating and merging pull requests",
        optional: false,
        probe: Some("pulls?per_page=1"),
    },
    RequiredPermission {
        permission: "checks",
        level: PermissionLevel::Read,
        feature: "check runs, suites, annotations and the status rollup that gate landing",
        optional: false,
        probe: Some("commits/{ref}/check-runs?per_page=1"),
    },
    RequiredPermission {
        permission: "statuses",
        level: PermissionLevel::Read,
        feature: "commit statuses and status contexts in the rollup",
        optional: false,
        probe: Some("commits/{ref}/status"),
    },
    RequiredPermission {
        permission: "actions",
        level: PermissionLevel::Write,
        feature: "reading workflow runs, jobs and logs; re-running failed jobs",
        optional: false,
        probe: Some("actions/runs?per_page=1"),
    },
    RequiredPermission {
        permission: "workflows",
        level: PermissionLevel::Write,
        feature: "pushing a branch that changes a file under .github/workflows/",
        optional: true,
        probe: None,
    },
    RequiredPermission {
        permission: "issues",
        level: PermissionLevel::Write,
        feature: "creating task labels",
        optional: false,
        probe: Some("labels?per_page=1"),
    },
    RequiredPermission {
        permission: "vulnerability_alerts",
        level: PermissionLevel::Read,
        feature: "the security sweep's Dependabot alerts",
        optional: true,
        probe: Some("dependabot/alerts?per_page=1"),
    },
    RequiredPermission {
        permission: "security_events",
        level: PermissionLevel::Read,
        feature: "the security sweep's code scanning alerts",
        optional: true,
        probe: Some("code-scanning/alerts?per_page=1"),
    },
    RequiredPermission {
        permission: "secret_scanning_alerts",
        level: PermissionLevel::Read,
        feature: "the security sweep's secret scanning alerts",
        optional: true,
        probe: Some("secret-scanning/alerts?per_page=1"),
    },
];

/// The access level a permission needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    /// Read access.
    Read,
    /// Read and write access.
    Write,
}

impl PermissionLevel {
    /// GitHub's spelling of the level.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// One GitHub repository permission Orbit needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequiredPermission {
    /// GitHub's name for the permission, such as `checks`.
    pub permission: &'static str,
    /// The level Orbit needs.
    pub level: PermissionLevel,
    /// The Orbit feature that needs it.
    pub feature: &'static str,
    /// Whether a host may leave it out and lose only that feature.
    pub optional: bool,
    /// A cheap read that GitHub refuses without this permission, as a
    /// `gh api` endpoint relative to the repository (`repos/<owner>/<repo>/`),
    /// where `{ref}` is the default branch. `None` when GitHub offers no read
    /// that shows the permission.
    pub probe: Option<&'static str>,
}

impl RequiredPermission {
    /// `checks=read`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}={}", self.permission, self.level.as_str())
    }
}

/// The `gh api` endpoint that probes `permission` on `repository`
/// (`owner/repo`) at `reference`, or `None` when it has no probe.
#[must_use]
pub fn probe_endpoint(
    permission: &RequiredPermission,
    repository: &str,
    reference: &str,
) -> Option<String> {
    let probe = permission.probe?;
    let path = probe.replace("{ref}", reference);
    Some(if path.is_empty() {
        format!("repos/{repository}")
    } else {
        format!("repos/{repository}/{path}")
    })
}

/// The sentence a permission failure appends: the required set from
/// [`REQUIRED_PERMISSIONS`] and where to see which one is missing.
#[must_use]
pub fn permission_failure_hint() -> String {
    let required = REQUIRED_PERMISSIONS
        .iter()
        .filter(|row| !row.optional)
        .map(RequiredPermission::label)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "GitHub refused a permission the host's credential lacks. Orbit needs {required}; \
         run `orbit doctor` to see which one is refused"
    )
}
