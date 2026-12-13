//! The base check cache shared by recovery admission and attention.
//! The detached baseline refresh writes observations. Reads stay local.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::io::{
    open_read_only_no_follow, try_with_exclusive_file_lock, write_private_text_beneath,
};
use orbit_common::security::release::sha256_hex;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use crate::runtime::task_pr_forge::TaskPrForge;

const REFRESH_INTERVAL: Duration = Duration::minutes(5);

#[derive(Serialize, Deserialize)]
struct BaseObservation {
    observed_at: DateTime<Utc>,
    tracking_head: Option<String>,
    green: bool,
}

pub(super) struct BaseCheckCache<'a> {
    pub(super) repo: &'a Path,
    pub(super) state_dir: &'a Path,
}

impl BaseCheckCache<'_> {
    /// A positive observation made after the wait started, on the last known tip.
    pub(super) fn green_since(&self, branch: &str, since: DateTime<Utc>) -> bool {
        self.read(branch).is_some_and(|state| {
            state.green
                && state.observed_at >= since
                && state.tracking_head == self.tracking_head(branch)
        })
    }

    /// A cache miss, a moved ref or an overdue observation needs a fresh read.
    /// An unsuccessful probe also spends the backoff.
    pub(super) fn needs_refresh(&self, branch: &str) -> bool {
        self.read(branch).is_none_or(|state| {
            Utc::now() - state.observed_at >= REFRESH_INTERVAL
                || state.tracking_head != self.tracking_head(branch)
        })
    }

    pub(super) fn observe(
        &self,
        forge: &dyn TaskPrForge,
        branch: &str,
        deadline: Instant,
    ) -> Result<(), OrbitError> {
        if !self.needs_refresh(branch) {
            return Ok(());
        }
        let name = cache_name(branch);
        let path = self.state_dir.join(&name);
        try_with_exclusive_file_lock(&path, "refresh base check observation", || {
            if !self.needs_refresh(branch) {
                return Ok::<_, OrbitError>(());
            }
            let observed_at = Utc::now();
            let tracking_head = self.tracking_head(branch);
            let result = forge.base_branch_checks(self.repo, branch, deadline);
            let state = BaseObservation {
                observed_at,
                tracking_head,
                green: matches!(&result, Ok(Some(checks)) if checks.green),
            };
            let contents = serde_json::to_string(&state).map_err(|error| {
                OrbitError::Execution(format!("encode base check observation: {error}"))
            })?;
            write_private_text_beneath(self.state_dir, Path::new(""), &name, &contents)?;
            result.map(|_| ())
        })?;
        Ok(())
    }

    fn read(&self, branch: &str) -> Option<BaseObservation> {
        let path = self.state_dir.join(cache_name(branch));
        let file = open_read_only_no_follow(&path).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > 4096 {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};

            // SAFETY: geteuid reads only the calling process's identity.
            if metadata.uid() != unsafe { libc::geteuid() }
                || metadata.permissions().mode() & 0o077 != 0
            {
                return None;
            }
        }
        serde_json::from_reader(file.take(4096)).ok()
    }

    fn tracking_head(&self, branch: &str) -> Option<String> {
        let repo = git2::Repository::open(self.repo).ok()?;
        let head = repo
            .refname_to_id(&format!("refs/remotes/origin/{branch}"))
            .ok()?;
        Some(head.to_string())
    }
}

fn cache_name(branch: &str) -> String {
    format!("attention-base-{}.json", sha256_hex(branch.as_bytes()))
}
