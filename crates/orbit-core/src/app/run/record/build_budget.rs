//! Read-only host capacity warnings for running local and pull drains.

use orbit_common::OrbitError;
use orbit_common::process::build_budget::BuildBudgetCapacity;
use orbit_store::contract::JobRunQuery;
use serde::Serialize;

use crate::runtime::Host;

/// The admission wrapper a checkout ships to wait for host build slots. A
/// checkout without it never waits, so a slot limit governs none of its builds.
const ADMISSION_WRAPPER: &str = "scripts/build-budget.py";

/// A running drain whose worker ceiling exceeds this host's build slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildBudgetWarning {
    pub run_id: String,
    pub concurrency: u32,
    pub build_slots: u32,
    /// The settings path as display text: a native path need not be UTF-8,
    /// and this report is serialized.
    pub settings_file: String,
    pub message: String,
}

/// Compare each running drain's effective worker ceiling with host build
/// slots, for a checkout that ships the admission wrapper. This observation
/// never reconciles, resizes, or reserves work.
pub(crate) fn build_budget_capacity_warnings(
    rt: &Host,
) -> Result<Vec<BuildBudgetWarning>, OrbitError> {
    // Read settings before the participation check, so an invalid setting
    // is still reported as an advisory error in every checkout.
    let budget = BuildBudgetCapacity::read(&orbit_common::Env::capture())?;
    // The wrapper counts only as a regular file inside the checkout, so a
    // link that resolves elsewhere is not a shipped wrapper. `Path::starts_with`
    // after canonicalize is a CodeQL rust/path-injection barrier when kept
    // inline. An unmodeled helper wrapping the check does not count; a helper
    // registered in `.github/codeql/extensions/orbit-rust-path-validation/path-validation.yaml`
    // does, as `orbit_common::fs::file_lock::validated_lock_holder_parent`
    // shows. `is_file` runs on the canonical path.
    let (Ok(repo_root), Ok(wrapper)) = (
        std::fs::canonicalize(&rt.base().paths().repo_root),
        std::fs::canonicalize(rt.base().paths().repo_root.join(ADMISSION_WRAPPER)),
    ) else {
        return Ok(Vec::new());
    };
    if !wrapper.starts_with(&repo_root) || !wrapper.is_file() {
        return Ok(Vec::new());
    }
    let mut warnings = Vec::new();
    for job_id in orbit_types::workflow::DRAIN_JOBS.iter().copied() {
        for run in rt
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(job_id.into()),
                active_only: true,
                include_steps: false,
                ..Default::default()
            })?
        {
            if run.state == orbit_types::workflow::JobRunState::Pending {
                continue;
            }
            let submitted = super::worker_limit::submitted_max_active_leaf_runs(rt, &run)?;
            let concurrency = super::action::read_run_state(rt.stored(), &run.run_id)?
                .map_or(submitted, |state| {
                    state.effective_max_active_leaf_runs(submitted)
                });
            if let Some(message) = budget.warning(u64::from(concurrency)) {
                warnings.push(BuildBudgetWarning {
                    run_id: run.run_id,
                    concurrency,
                    build_slots: budget.slots,
                    settings_file: budget.settings_file.display().to_string(),
                    message,
                });
            }
        }
    }
    Ok(warnings)
}
