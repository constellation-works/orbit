use orbit_common::OrbitError;
use orbit_types::identity::Crew;
use orbit_types::workflow::automation::members::PreparationFreshness;
use orbit_types::workflow::{
    COMMIT_ORCHESTRATED_BY_TRAILER, COMMIT_REGRESSION_TRAILERS, CommitEmails, ConventionTemplate,
    CrewPurpose, DeliveryConventions, PR_DRAFT, PR_FRESHNESS_SECTION, PR_ORCHESTRATION_TRAILER,
    PR_SCREENSHOT_SECTION, PR_SIGNATURE, PrBodyTemplateSource, TemplateSurface,
};
use std::collections::BTreeMap;
use std::path::Path;

use super::machine::{
    AUTO_CONCURRENCY_PROFILE_WINDOW, AutoConcurrencySettings, MachineSettings,
    ResourceThrottleSettings, ScriptCeilingSettings, WorkerContainmentSettings,
};
use super::resolve::resolve_default_crew;
use super::table::ConfigSnapshot;
use crate::crew::auto_effort::AUTO_EFFORT_EXPLORE_SHARE;
use crate::crew_pools::DEFAULT_FINAL_RECOVERY_CREWS;

/// Admitted `workflow.mid_run_steering.*`: whether this workspace records
/// steering watermarks, and the promotion gate's round budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidRunSteeringSettings {
    /// `workflow.mid_run_steering.enabled` (default `false`).
    pub enabled: bool,
    /// `workflow.mid_run_steering.max_rounds` (default 2).
    pub max_rounds: u8,
}

/// Admitted `workflow.standing_drain.*`: whether the owner's clock may
/// resubmit a bounded drain, and the flags and bounds every keeper drain
/// carries. The default is off with the documented bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandingDrainSettings {
    /// `workflow.standing_drain.enabled` (default `false`).
    pub enabled: bool,
    /// `workflow.standing_drain.window` in seconds (default 24 h).
    pub window_seconds: u64,
    /// `workflow.standing_drain.concurrency`; `None` uses the job default.
    pub concurrency: Option<u32>,
    /// `workflow.standing_drain.complete` (default `false`).
    pub complete: bool,
    /// `workflow.standing_drain.approve_proposed` (default `false`).
    pub approve_proposed: bool,
    /// `workflow.standing_drain.auto_fix` (default `false`).
    pub auto_fix: bool,
    /// `workflow.standing_drain.min_resubmit_interval` in seconds (default 10 min).
    pub min_resubmit_interval_seconds: u64,
    /// `workflow.standing_drain.max_failed_resubmits` (default 3).
    pub max_failed_resubmits: u32,
}

impl Default for StandingDrainSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            window_seconds: super::resolve::DEFAULT_STANDING_DRAIN_WINDOW_SECONDS,
            concurrency: None,
            complete: false,
            approve_proposed: false,
            auto_fix: false,
            min_resubmit_interval_seconds:
                super::resolve::DEFAULT_STANDING_DRAIN_MIN_RESUBMIT_SECONDS,
            max_failed_resubmits: 3,
        }
    }
}

/// Admitted `experiments.*`: the workspace's experiment policy. Experiment
/// definitions are store records, not configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct ExperimentSettings {
    /// `experiments.enabled` (default `false`).
    pub enabled: bool,
    /// `experiments.config_keys` (default empty).
    pub config_keys: Vec<String>,
}

/// Admitted `resident.seats`, `resident.shift_start`, and `resident.keeper.enabled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentSeatSettings {
    /// `resident.seats` (default empty): owned workspace names mapped to crew references.
    pub seats: BTreeMap<String, String>,
    /// `resident.shift_start` (default `"07:00"`): local 24-hour time `HH:MM`.
    pub shift_start: String,
    /// `resident.keeper.enabled` (default `false`).
    pub keeper_enabled: bool,
}

impl Default for ResidentSeatSettings {
    fn default() -> Self {
        Self {
            seats: BTreeMap::new(),
            shift_start: super::resolve::DEFAULT_RESIDENT_SHIFT_START.to_string(),
            keeper_enabled: false,
        }
    }
}

/// Which document an admission sees: a layered load (both files merged, or
/// one effective layer), or one file read alone, whose cross-layer
/// references the layered load checks instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdmissionScope {
    /// The merged or effective document.
    Layered,
    /// One file alone: `workflow.type_complexity_crews` may name a type the
    /// other layer's `workflow.task_types` defines.
    File,
}

/// Memory threshold used by an admission view.
#[derive(Debug, Clone, Copy)]
pub(crate) enum AutoConcurrencyMemoryThreshold {
    EffectiveLayer,
    Global(u8),
    Skip,
}

/// How one admission view checks the snapshot it builds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AdmissionOptions<'a> {
    /// Whether the view requires a default-crew selection from this layer.
    pub(crate) require_default_crew: bool,
    /// Host-wide auto-concurrency memory check.
    pub(crate) auto_memory_threshold: AutoConcurrencyMemoryThreshold,
    /// Which document the admission sees.
    pub(crate) scope: AdmissionScope,
    /// The crews `acts.council` resolves against when they are not the
    /// view's own: a layered load passes the global file's crews, because
    /// the host reads `[acts]` from the global file alone. `None` resolves
    /// the council against the same crews as every other setting.
    pub(crate) acts_crews: Option<&'a BTreeMap<String, Crew>>,
}

impl ConfigSnapshot {
    pub(super) fn finish_admission(
        &mut self,
        crews: &BTreeMap<String, Crew>,
        env_default: Option<&str>,
        require_default_crew: bool,
        scope: AdmissionScope,
        acts_crews: Option<&BTreeMap<String, Crew>>,
    ) -> Result<(), OrbitError> {
        crate::crew_auto_effort::admit_auto_effort_bands(&self.workflow_auto_effort_bands, crews)?;
        // `<crew>@auto` needs bands for its crew. A single-file view may
        // take them from the other layer, so it checks only where the entry
        // may appear; the layered load checks the bands.
        let auto_bands = self.workflow_auto_effort_bands.clone();
        let auto = AutoEntries::Admitted((scope == AdmissionScope::Layered).then_some(&auto_bands));
        for (pool, setting) in [
            (
                &mut self.workflow_low_complexity_crews,
                "workflow.low_complexity_crews",
            ),
            (
                &mut self.workflow_medium_complexity_crews,
                "workflow.medium_complexity_crews",
            ),
            (
                &mut self.workflow_hard_complexity_crews,
                "workflow.hard_complexity_crews",
            ),
            (
                &mut self.workflow_xhard_complexity_crews,
                "workflow.xhard_complexity_crews",
            ),
            (
                &mut self.workflow_purpose_crews_task_pilot,
                "workflow.purpose_crews.task_pilot",
            ),
        ] {
            admit_crew_pool(pool, crews, setting, auto)?;
        }
        crate::crew_pools::admit_type_complexity_crews(
            &mut self.workflow_type_complexity_crews,
            (scope == AdmissionScope::Layered).then_some(self.workflow_task_types.as_slice()),
            crews,
            match auto {
                AutoEntries::Admitted(bands) => bands,
                AutoEntries::Refused => None,
            },
        )?;
        for (pool, setting) in [
            (
                &mut self.workflow_purpose_crews_auto_fix,
                "workflow.purpose_crews.auto_fix",
            ),
            (
                &mut self.workflow_purpose_crews_baseline_red_repair,
                "workflow.purpose_crews.baseline_red_repair",
            ),
            (
                &mut self.workflow_purpose_crews_failure_recovery,
                "workflow.purpose_crews.failure_recovery",
            ),
            (
                &mut self.workflow_purpose_crews_pilot_warning_triage,
                "workflow.purpose_crews.pilot_warning_triage",
            ),
            (
                &mut self.workflow_purpose_crews_sweep_tasks,
                "workflow.purpose_crews.sweep_tasks",
            ),
        ] {
            admit_crew_pool(pool, crews, setting, AutoEntries::Refused)?;
        }
        if let Some(pool) = self.workflow_purpose_crews_review.as_mut() {
            admit_crew_pool(pool, crews, crate::operation::REVIEW_CREW_KEY, auto)?;
        }
        if let Some(pool) = self.workflow_purpose_crews_pre_landing_review.as_mut() {
            admit_crew_pool(
                pool,
                crews,
                crate::operation::PRE_LANDING_REVIEW_CREW_KEY,
                auto,
            )?;
        }
        self.workflow_purpose_crews_final_recovery = Some(admit_final_recovery_crews(
            self.workflow_purpose_crews_final_recovery.take(),
            crews,
        )?);
        self.workflow_default_crew = resolve_default_crew(
            self.workflow_default_crew.take(),
            crews,
            env_default,
            require_default_crew,
        )?;
        match acts_crews {
            Some(global_crews) => self.admit_acts(global_crews, true)?,
            None => self.admit_acts(crews, false)?,
        }
        for (seat, crew_ref) in &mut self.resident_seats {
            let resolved =
                orbit_types::identity::resolve_crew(crew_ref, crews).map_err(|error| {
                    OrbitError::InvalidInput(format!("resident.seats.{seat}: {error}"))
                })?;
            *crew_ref = resolved.name;
        }
        crate::provider_limit::validate_budget_crews(&self.workflow_provider_limit_budgets, crews)?;
        crate::provider_limit::validate_override_crews(
            &self.workflow_provider_limit_overrides,
            crews,
        )?;
        let resources = self.resource_throttle();
        let auto_concurrency = self.auto_concurrency();
        if AUTO_CONCURRENCY_PROFILE_WINDOW < auto_concurrency.min_profile_deliveries {
            return Err(OrbitError::InvalidInput(format!(
                "machine.auto_concurrency.min_profile_deliveries must be at most the \
                 {AUTO_CONCURRENCY_PROFILE_WINDOW}-delivery profile window"
            )));
        }
        for (resource, high, resume) in [
            (
                "cpu",
                resources.cpu_high_percent,
                resources.cpu_resume_percent,
            ),
            (
                "memory",
                resources.memory_high_percent,
                resources.memory_resume_percent,
            ),
            (
                "disk",
                resources.disk_high_percent,
                resources.disk_resume_percent,
            ),
        ] {
            if resume >= high {
                return Err(OrbitError::InvalidInput(format!(
                    "workflow.resource_throttle.{resource}_resume_percent must be less than {resource}_high_percent"
                )));
            }
        }
        self.machine().check_complete()?;
        Ok(())
    }

    /// The admitted `workflow.purpose_crews.final_recovery` pool; empty
    /// disables final recovery. Admission always fills the field, so `None`
    /// never reaches here.
    pub fn final_recovery_crews(&self) -> &[String] {
        self.workflow_purpose_crews_final_recovery
            .as_deref()
            .unwrap_or_default()
    }

    /// The admitted `review.timing`.
    pub fn review_timing(&self) -> crate::operation::ReviewTimingSetting {
        self.review_timing
    }

    /// The admitted `workflow.purpose_crews.<purpose>` pools.
    pub fn purpose_crews(&self) -> crate::PurposeCrewPools {
        crate::PurposeCrewPools::new([
            (
                CrewPurpose::TaskPilot,
                self.workflow_purpose_crews_task_pilot.clone(),
            ),
            (
                CrewPurpose::FailureRecovery,
                self.workflow_purpose_crews_failure_recovery.clone(),
            ),
            (
                CrewPurpose::AutoFix,
                self.workflow_purpose_crews_auto_fix.clone(),
            ),
            (
                CrewPurpose::BaselineRedRepair,
                self.workflow_purpose_crews_baseline_red_repair.clone(),
            ),
            (
                CrewPurpose::SweepTasks,
                self.workflow_purpose_crews_sweep_tasks.clone(),
            ),
            (
                CrewPurpose::PilotWarningTriage,
                self.workflow_purpose_crews_pilot_warning_triage.clone(),
            ),
        ])
    }

    /// The admitted `workflow.auto_effort.bands` policy that resolves
    /// `<crew>@auto` pool entries, at the fixed
    /// `AUTO_EFFORT_EXPLORE_SHARE`.
    pub fn auto_effort(&self) -> crate::AutoEffortPolicy {
        crate::AutoEffortPolicy::new(
            self.workflow_auto_effort_bands.clone(),
            AUTO_EFFORT_EXPLORE_SHARE,
        )
    }

    /// The admitted `workflow.type_complexity_crews.<type>.<tier>` pools.
    pub fn type_complexity_crews(&self) -> crate::TypeComplexityCrewPools {
        crate::TypeComplexityCrewPools::from_table(&self.workflow_type_complexity_crews)
    }

    /// This machine's identity, as admitted from the same registry rows every
    /// other consumer reads.
    pub fn machine(&self) -> MachineSettings {
        MachineSettings {
            id: self.machine_id.clone(),
            name: self.machine_name.clone(),
            task_prefix: self.machine_task_prefix.clone(),
        }
    }
}

impl ConfigSnapshot {
    /// The admitted `[workflow.task_pilot_freshness]` table: the global layer
    /// a routine's `trigger.state.freshness` overrides.
    pub fn task_pilot_freshness(&self) -> PreparationFreshness {
        PreparationFreshness {
            material_fields: self.workflow_task_pilot_freshness_material_fields.clone(),
            source_sensitivity: self.workflow_task_pilot_freshness_source_sensitivity,
        }
        .normalized()
    }

    /// The admitted `machine.worker_*` limits.
    pub fn worker_containment(&self) -> WorkerContainmentSettings {
        WorkerContainmentSettings {
            mode: self.machine_worker_containment,
            memory_high: self.machine_worker_memory_high,
            memory_max: self.machine_worker_memory_max,
            tasks_max: self.machine_worker_tasks_max,
            cpu_quota_percent: self.machine_worker_cpu_quota,
        }
    }

    /// The admitted `machine.script_*` ceilings.
    pub fn script_ceilings(&self) -> ScriptCeilingSettings {
        ScriptCeilingSettings {
            timeout_max_seconds: self.machine_script_timeout_max_seconds,
            scratch_max_bytes: self.machine_script_scratch_max_bytes,
        }
    }
}

impl Default for ConfigSnapshot {
    fn default() -> Self {
        let document = toml::Value::Table(toml::map::Map::new());
        ConfigSnapshot::admit(
            &document,
            Path::new("<built-in defaults>"),
            &default_admission_crews(),
            None,
            AdmissionOptions {
                require_default_crew: true,
                auto_memory_threshold: AutoConcurrencyMemoryThreshold::EffectiveLayer,
                scope: AdmissionScope::Layered,
                acts_crews: None,
            },
        )
        .unwrap_or_else(|error| panic!("built-in configuration defaults must admit: {error}"))
    }
}

/// Whether a pool's key admits `<crew>@auto` entries, and the bands they
/// need (`None`: a single-file view, whose bands the layered load checks).
#[derive(Clone, Copy)]
enum AutoEntries<'a> {
    Admitted(Option<&'a BTreeMap<String, Vec<crate::AutoEffortBand>>>),
    Refused,
}

impl ConfigSnapshot {
    /// The admitted host-wide `[machine.auto_concurrency]` thresholds.
    pub fn auto_concurrency(&self) -> AutoConcurrencySettings {
        AutoConcurrencySettings {
            mode: self.machine_auto_concurrency_mode,
            admit_cpu_percent: self.machine_auto_concurrency_admit_cpu_percent,
            min_profile_deliveries: self.machine_auto_concurrency_min_profile_deliveries,
        }
    }

    /// The admitted `workflow.lock_modes` entries, compiled. Admission has
    /// already compiled every pattern, so an error here is a snapshot built
    /// around admission.
    pub fn footprint_lock_modes(
        &self,
    ) -> Result<orbit_common::fs::lock_mode::FootprintLockModes, OrbitError> {
        orbit_common::fs::lock_mode::FootprintLockModes::new(&self.workflow_lock_modes).map_err(
            |reason| {
                OrbitError::InvalidInput(format!("{} {reason}", crate::lock_modes::LOCK_MODES_KEY))
            },
        )
    }

    /// The admitted `workflow.mid_run_steering.*` settings.
    pub fn mid_run_steering(&self) -> MidRunSteeringSettings {
        MidRunSteeringSettings {
            enabled: self.workflow_mid_run_steering_enabled,
            max_rounds: self.workflow_mid_run_steering_max_rounds,
        }
    }

    /// The admitted `workflow.standing_drain.*` settings.
    pub fn standing_drain(&self) -> StandingDrainSettings {
        StandingDrainSettings {
            enabled: self.workflow_standing_drain_enabled,
            window_seconds: self.workflow_standing_drain_window,
            concurrency: self.workflow_standing_drain_concurrency,
            complete: self.workflow_standing_drain_complete,
            approve_proposed: self.workflow_standing_drain_approve_proposed,
            auto_fix: self.workflow_standing_drain_auto_fix,
            min_resubmit_interval_seconds: self.workflow_standing_drain_min_resubmit_interval,
            max_failed_resubmits: self.workflow_standing_drain_max_failed_resubmits,
        }
    }

    /// The admitted `experiments.*` settings.
    pub fn experiments(&self) -> ExperimentSettings {
        ExperimentSettings {
            enabled: self.experiments_enabled,
            config_keys: self.experiments_config_keys.clone(),
        }
    }

    /// The admitted `resident.seats`, `resident.shift_start`, and
    /// `resident.keeper.enabled` settings.
    pub fn resident_seats(&self) -> ResidentSeatSettings {
        ResidentSeatSettings {
            seats: self.resident_seats.clone(),
            shift_start: self.resident_shift_start.clone(),
            keeper_enabled: self.resident_keeper_enabled,
        }
    }

    /// Admitted host resource thresholds, shared by dashboard and admission consumers.
    pub fn resource_throttle(&self) -> ResourceThrottleSettings {
        ResourceThrottleSettings {
            enabled: self.workflow_resource_throttle_enabled,
            cpu_source: self.workflow_resource_throttle_cpu_source.clone(),
            cpu_high_percent: self.workflow_resource_throttle_cpu_high_percent,
            cpu_resume_percent: self.workflow_resource_throttle_cpu_resume_percent,
            memory_high_percent: self.workflow_resource_throttle_memory_high_percent,
            memory_resume_percent: self.workflow_resource_throttle_memory_resume_percent,
            disk_high_percent: self.workflow_resource_throttle_disk_high_percent,
            disk_resume_percent: self.workflow_resource_throttle_disk_resume_percent,
        }
    }
}

impl ConfigSnapshot {
    /// The admitted `pr.*`, `commit.*` and `branch.*` delivery conventions,
    /// with the fixed section and trailer switches [ORB-22808]. Admission
    /// already parsed every template, so each parses again here.
    pub fn delivery_conventions(&self) -> DeliveryConventions {
        let text = |key: &str, raw: &Option<String>| {
            raw.as_deref()
                .and_then(|raw| ConventionTemplate::parse(key, raw, TemplateSurface::Text).ok())
        };
        let defaults = DeliveryConventions::default();
        DeliveryConventions {
            pr_title: text("pr.title_template", &self.pr_title_template),
            pr_body: self
                .pr_body_template
                .as_deref()
                .and_then(|raw| PrBodyTemplateSource::parse("pr.body_template", raw).ok()),
            agent_sections: self.pr_agent_sections.clone(),
            required_sections: self.pr_required_sections.clone(),
            required_fields: self.pr_required_fields.clone(),
            missing_section: self.pr_missing_required_section,
            screenshot_section: PR_SCREENSHOT_SECTION,
            freshness_section: PR_FRESHNESS_SECTION,
            signature: PR_SIGNATURE,
            pr_orchestration_trailer: PR_ORCHESTRATION_TRAILER,
            labels: self.pr_labels.clone(),
            task_tag_labels: self.pr_task_tag_labels.clone(),
            task_type_labels: self.pr_task_type_labels.clone(),
            reviewers: self.pr_reviewers.clone(),
            draft: PR_DRAFT,
            commit_subject: self.commit_subject_template.as_deref().and_then(|raw| {
                ConventionTemplate::parse_commit_subject("commit.subject_template", raw).ok()
            }),
            commit_body: text("commit.body_template", &self.commit_body_template),
            commit_emails: CommitEmails {
                implementer: self.commit_implementer_email.clone(),
                reviewer: self.commit_reviewer_email.clone(),
                recovery: self.commit_recovery_email.clone(),
                committer: self.commit_committer_email.clone(),
            },
            orchestrated_by_trailer: COMMIT_ORCHESTRATED_BY_TRAILER,
            regression_trailers: COMMIT_REGRESSION_TRAILERS,
            branch_name: self
                .branch_name_template
                .as_deref()
                .and_then(|raw| ConventionTemplate::parse_branch("branch.name_template", raw).ok())
                .unwrap_or(defaults.branch_name),
            withheld_text_tags: if self.pr_publish_held_task_text {
                Vec::new()
            } else {
                self.workflow_approval_hold_tags.clone()
            },
        }
    }
}

/// The built-in crew registry a config without `[crews]` resolves to, so the
/// built-in snapshot admits the same defaults such a config does.
fn default_admission_crews() -> BTreeMap<String, Crew> {
    crate::crew_defaults::builtin_default_crews()
}

/// Admit one `workflow.*_complexity_crews` or `workflow.purpose_crews.*` value
/// in place, replacing it with its canonical `name[:weight]` rendering.
fn admit_crew_pool(
    pool: &mut Vec<String>,
    crews: &BTreeMap<String, Crew>,
    setting: &str,
    auto: AutoEntries<'_>,
) -> Result<(), OrbitError> {
    *pool = crate::canonical_crew_pool(pool, crews, setting)?.to_setting_value();
    match auto {
        AutoEntries::Refused => {
            crate::crew_auto_effort::check_auto_effort_entries(pool, setting, None)
        }
        AutoEntries::Admitted(Some(bands)) => {
            crate::crew_auto_effort::check_auto_effort_entries(pool, setting, Some(bands))
        }
        AutoEntries::Admitted(None) => Ok(()),
    }
}

/// Admit `workflow.purpose_crews.final_recovery`.
///
/// A written pool is admitted exactly like the complexity pools, so a typo
/// fails at load. An unset key is the built-in default, which names crews a
/// custom `[crews]` registry may not define; it keeps only the members that
/// registry does define rather than failing every command on such a host, and
/// a registry with none of them leaves final recovery disabled.
fn admit_final_recovery_crews(
    raw: Option<Vec<String>>,
    crews: &BTreeMap<String, Crew>,
) -> Result<Vec<String>, OrbitError> {
    let pool = match raw {
        Some(pool) => pool,
        None => DEFAULT_FINAL_RECOVERY_CREWS
            .iter()
            .filter(|entry| {
                let name = entry
                    .rsplit_once(crate::crew_pools::WEIGHT_SEPARATOR)
                    .map_or(**entry, |(name, _)| name);
                crews.contains_key(name)
            })
            .map(ToString::to_string)
            .collect(),
    };
    let pool = crate::canonical_crew_pool(&pool, crews, "workflow.purpose_crews.final_recovery")?
        .to_setting_value();
    crate::crew_auto_effort::check_auto_effort_entries(
        &pool,
        "workflow.purpose_crews.final_recovery",
        None,
    )?;
    Ok(pool)
}
