use orbit_common::OrbitError;
use std::path::Path;

use super::resolve::{
    resolve_machine_id, resolve_machine_name, resolve_task_prefix, resolve_web_trusted_hosts,
    resolve_web_trusted_logins,
};
use crate::config_document;
use crate::memory_limit::MemoryLimit;

/// Maximum forecast non-reclaimable memory as a share of host memory.
///
/// The former `machine.auto_concurrency.admit_memory_percent` default, fixed when the key was removed [ORB-22808].
pub const AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT: u8 = 75;

/// Number of recent completed deliveries retained per profile key.
///
/// The former `machine.auto_concurrency.profile_window` default, fixed when the key was removed [ORB-22808].
pub const AUTO_CONCURRENCY_PROFILE_WINDOW: u32 = 50;

/// Maximum forecast horizon for a candidate, in minutes.
///
/// The former `machine.auto_concurrency.horizon_cap_minutes` default, fixed when the key was removed [ORB-22808].
pub const AUTO_CONCURRENCY_HORIZON_CAP_MINUTES: u32 = 120;

/// Maximum time the queue head may wait before it blocks backfilling, in minutes.
///
/// The former `machine.auto_concurrency.head_max_wait_minutes` default, fixed when the key was removed [ORB-22808].
pub const AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES: u32 = 30;

/// Consecutive protected passes without a better miss before the queue head is reported stuck.
///
/// The former `machine.auto_concurrency.head_stuck_passes` default, fixed when the key was removed [ORB-22808].
pub const AUTO_CONCURRENCY_HEAD_STUCK_PASSES: u32 = 20;

/// Resource limits for each detached pipeline worker (`machine.worker_*`).
///
/// Values are already admitted: memory limits are typed [`MemoryLimit`]s, so
/// a consumer only formats them for the service manager and has nothing left
/// to reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerContainmentSettings {
    /// The admitted worker containment mode.
    pub mode: crate::WorkerContainmentMode,
    /// `machine.worker_memory_high` — throttling threshold.
    pub memory_high: MemoryLimit,
    /// `machine.worker_memory_max` — hard limit; OOM kills stay inside the run.
    pub memory_max: MemoryLimit,
    /// `machine.worker_tasks_max` — process/thread ceiling.
    pub tasks_max: u32,
    /// `machine.worker_cpu_quota` — CPU ceiling as a percentage of one core;
    /// 0 sets no CPU limit.
    pub cpu_quota_percent: u32,
}

impl WorkerContainmentSettings {
    /// Whether workers use containment.
    pub fn is_enabled(&self) -> bool {
        self.mode != crate::WorkerContainmentMode::Off
    }

    /// Whether uncontained workers are refused.
    pub fn is_strict(&self) -> bool {
        self.mode == crate::WorkerContainmentMode::Strict
    }
}

/// Host ceilings on what one sandboxed script may use (`machine.script_*`).
///
/// They are applied when the script runs, so each only lowers what a grant
/// records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptCeilingSettings {
    /// `machine.script_timeout_max_seconds` — longest wall-clock timeout.
    pub timeout_max_seconds: u64,
    /// `machine.script_scratch_max_bytes` — largest scratch directory.
    pub scratch_max_bytes: u64,
}

/// `[machine.web]`, admitted on its own: the dashboard's trusted hosts and
/// public origin.
///
/// `orbit web serve` reads only these keys, so an unrelated problem elsewhere
/// in the global file (or one a workspace layer masks) does not stop the
/// dashboard. Values go through the registry rows' own resolvers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineWebSettings {
    /// `machine.web.public_url` — normalized HTTP or HTTPS dashboard origin.
    pub public_url: Option<String>,
    /// `machine.web.trusted_hosts` — lowercase DNS names.
    pub trusted_hosts: Vec<String>,
    /// `machine.web.trusted_logins` — Tailscale login names.
    pub trusted_logins: Vec<String>,
}

impl MachineWebSettings {
    /// Admit `[machine.web]` from one already-parsed document.
    pub(crate) fn admit(document: &toml::Value, config_path: &Path) -> Result<Self, OrbitError> {
        Ok(Self {
            public_url: super::resolve::resolve_web_public_url(
                config_document::read_typed_config_value(
                    document,
                    "machine.web.public_url",
                    config_path,
                )?,
            )?,
            trusted_hosts: resolve_web_trusted_hosts(config_document::read_typed_config_value(
                document,
                "machine.web.trusted_hosts",
                config_path,
            )?)?,
            trusted_logins: resolve_web_trusted_logins(config_document::read_typed_config_value(
                document,
                "machine.web.trusted_logins",
                config_path,
            )?)?,
        })
    }
}

/// `[machine.delivery]`, admitted on its own, from the global file only: what
/// this host lets a caller do with a hand-built delivery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MachineDeliverySettings {
    /// `machine.delivery.agent_link` — whether an identified agent session
    /// may link a pull request to a task.
    pub agent_link: bool,
}

impl MachineDeliverySettings {
    /// Admit `[machine.delivery]` from one already-parsed document.
    pub(crate) fn admit(document: &toml::Value, config_path: &Path) -> Result<Self, OrbitError> {
        Ok(Self {
            agent_link: config_document::read_typed_config_value(
                document,
                "machine.delivery.agent_link",
                config_path,
            )?
            .unwrap_or(false),
        })
    }
}

/// The `[machine]` table, admitted on its own.
///
/// Identity is resolved on every runtime open and by `orbit init` before the
/// rest of the document is known to admit, so it is readable without resolving
/// crews, execution policy, or review preferences. The values still go
/// through the registry rows' own resolvers, so there is exactly one validator
/// and `orbit config get machine.id` cannot disagree with a runtime open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineSettings {
    /// `machine.id` — the stable generated `hm_…` identity.
    pub id: Option<String>,
    /// `machine.name` — the operator-chosen display name.
    pub name: Option<String>,
    /// `machine.task_prefix` — the immutable task-id namespace.
    pub task_prefix: Option<String>,
}

impl MachineSettings {
    /// Admit `[machine]` from one already-parsed document.
    pub(crate) fn admit(document: &toml::Value, config_path: &Path) -> Result<Self, OrbitError> {
        let settings = Self {
            id: resolve_machine_id(config_document::read_typed_config_value(
                document,
                "machine.id",
                config_path,
            )?)?,
            name: resolve_machine_name(config_document::read_typed_config_value(
                document,
                "machine.name",
                config_path,
            )?)?,
            task_prefix: resolve_task_prefix(config_document::read_typed_config_value(
                document,
                "machine.task_prefix",
                config_path,
            )?)?,
        };
        settings.check_complete()?;
        Ok(settings)
    }

    /// The complete identity, or `None` when no `[machine]` table exists.
    /// A partial table never reaches here — `check_complete` refuses it.
    pub fn complete(self) -> Option<(String, String, String)> {
        Some((self.id?, self.name?, self.task_prefix?))
    }

    /// `[machine]` is one identity, not three independent settings: a file
    /// either carries the whole table or none of it. A partial table is a hand
    /// edit that would otherwise resolve to a machine with no id or no
    /// namespace, so it fails closed naming the missing keys.
    pub(super) fn check_complete(&self) -> Result<(), OrbitError> {
        let present = [
            ("machine.id", self.id.is_some()),
            ("machine.name", self.name.is_some()),
            ("machine.task_prefix", self.task_prefix.is_some()),
        ];
        if present.iter().all(|(_, set)| *set) || present.iter().all(|(_, set)| !*set) {
            return Ok(());
        }
        let missing = present
            .iter()
            .filter(|(_, set)| !*set)
            .map(|(key, _)| *key)
            .collect::<Vec<_>>()
            .join(", ");
        Err(OrbitError::InvalidInput(format!(
            "[machine] is incomplete: {missing} must be set alongside the keys already present; \
             run `orbit init` to create this machine's identity"
        )))
    }
}

/// High-water and recovery thresholds for the host resource verdict.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ResourceThrottleSettings {
    /// Evaluate a throttle verdict while always retaining pressure telemetry.
    pub enabled: bool,
    /// CPU signal: `load` (default) or measured `utilization`.
    pub cpu_source: String,
    /// CPU high-water percentage.
    pub cpu_high_percent: u8,
    /// CPU recovery percentage, strictly below the high-water mark.
    pub cpu_resume_percent: u8,
    /// Memory high-water percentage.
    pub memory_high_percent: u8,
    /// Memory recovery percentage.
    pub memory_resume_percent: u8,
    /// Disk high-water percentage.
    pub disk_high_percent: u8,
    /// Disk recovery percentage.
    pub disk_resume_percent: u8,
}

/// Host-wide delivery admission thresholds and profile bounds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AutoConcurrencySettings {
    /// Whether forecast-based admission is disabled, observed, or enforced.
    pub mode: orbit_types::workflow::AutoConcurrencyMode,
    /// Maximum forecast CPU utilization as a share of host cores.
    pub admit_cpu_percent: u8,
    /// Minimum completed deliveries a profile key needs before use without fallback.
    pub min_profile_deliveries: u32,
}

impl AutoConcurrencySettings {
    pub(crate) fn validate_memory_high_percent(
        resource_throttle_memory_high_percent: u8,
    ) -> Result<(), OrbitError> {
        if AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT >= resource_throttle_memory_high_percent {
            return Err(OrbitError::InvalidInput(format!(
                "global workflow.resource_throttle.memory_high_percent ({resource_throttle_memory_high_percent}) must be greater than the {AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT}% auto-concurrency memory admission ceiling"
            )));
        }
        Ok(())
    }
}
