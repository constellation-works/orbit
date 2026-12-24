//! Host lifecycle, forge, and resource probes.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{AdmissionForecastRecord, AdmissionLoad, NewAdmissionReservation};
use orbit_types::task::NO_DIFF_EXPECTED_TAG;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use super::forge::TaskPrForge;
#[cfg(any(test, feature = "test-support"))]
use super::resource::HostResourceProbe;
use super::resource::accuracy::{AccuracySelection, ForecastAccuracy, forecast_accuracy};
use super::resource::delivery::delivery_jobs;
#[cfg(any(test, feature = "test-support"))]
use super::resource::forecast::HostLoadProbe;
use super::resource::forecast::{
    AdmissionReservationRequest, BASELINE_HISTORY_MINUTES, ForecastDecision, HostCapacity,
    HostLoadForecast, RESERVATION_TTL_MINUTES, build_forecast,
};
use super::resource::profile::{
    ProfileBounds, ProfileLookup, ProfileMatch, ProfileSet, build_uncached,
};
use super::resource::{HostResourceMonitor, HostResourceStatus, ResourceAdmission};
#[cfg(any(test, feature = "test-support"))]
use super::signal::HostSignalProbe;
use super::signal::ScheduledShutdown;
use crate::base::Base;
use crate::host::Host;
use crate::stored::Stored;

/// Days an execution claim in this workspace counts as evidence that the
/// claiming host serves it for creation-time crew draws. Fixed, not a
/// config key: a follower that stops pulling ages out after the window.
const SERVING_CLAIM_EVIDENCE_DAYS: i64 = 7;

impl Base {
    /// The operating system this runtime admits tasks for: what local
    /// admission checks a task's `os:` tags against, and what a pull drain
    /// declares to its owner.
    pub fn host_os(&self) -> Option<orbit_types::task::HostOs> {
        self.host_os
    }

    /// This host's admitted `machine.labels`, without the implicit OS label.
    pub fn machine_labels(&self) -> &[String] {
        self.settings().machine_labels()
    }

    /// The capability labels this host carries for a task's
    /// `requires_labels`: its `machine.labels` plus its OS as an implicit
    /// label. Local admission checks a task against this set, and a pull
    /// drain declares the configured part to its owner beside its OS.
    pub fn host_labels(&self) -> std::collections::BTreeSet<String> {
        orbit_types::task::effective_host_labels(self.machine_labels(), self.host_os)
    }
}

impl crate::Base {
    /// Admit tasks as a host running `os` would (`None`: an OS outside the
    /// `os:` namespace, which runs only untagged tasks). A fixture composes
    /// two runtimes in one process and gives each the OS it stands in for.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_host_os(mut self, os: Option<orbit_types::task::HostOs>) -> Self {
        self.host_os = os;
        self
    }

    /// Carry `labels` as this host's `machine.labels`, already normalized. A
    /// fixture composes a labelled host the way it composes
    /// [`Self::with_host_os`]; production runtimes take the admitted setting.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_machine_labels(mut self, labels: Vec<String>) -> Self {
        self.settings.set_machine_labels(labels);
        self
    }

    /// Declare the registered remote hosts, by machine id, with the
    /// operating system recorded for each at registration. The composition
    /// layer reads them from the host registry; a fixture composes a fleet
    /// the same way it composes a host OS override. Registration is not
    /// service: [`Stored::serving_host_oses`] counts a listed host only when
    /// this workspace's claim records show it pulled here recently. This
    /// host's own OS always counts as serving and need not be listed.
    pub fn with_registered_host_oses(
        mut self,
        hosts: impl IntoIterator<Item = (String, orbit_types::task::HostOs)>,
    ) -> Self {
        self.registered_host_oses = hosts.into_iter().collect();
        self
    }

    /// Override [`super::signal::HOST_SHUTDOWN_HOLD_MINUTES`] for a
    /// fixture. Production runtimes keep the fixed horizon.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_host_shutdown_hold_minutes(mut self, minutes: u32) -> Self {
        self.settings.set_host_shutdown_hold_minutes(minutes);
        self
    }

    /// Override [`orbit_engine::WORKTREE_PARKED_RECLAIM_AFTER_HOURS`] for a
    /// fixture. Production runtimes keep the fixed window.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_worktree_parked_reclaim_after_hours(mut self, hours: u64) -> Self {
        self.settings.set_worktree_parked_reclaim_after_hours(hours);
        self
    }

    /// Override the auto-concurrency starvation guard's
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES`] and
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_STUCK_PASSES`] for a fixture.
    /// Production runtimes keep the fixed guard.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_auto_concurrency_head_guard(
        mut self,
        max_wait_minutes: u32,
        stuck_passes: u32,
    ) -> Self {
        self.settings
            .set_auto_concurrency_head_guard((max_wait_minutes, stuck_passes));
        self
    }
}

impl Host {
    #[cfg(feature = "test-support")]
    pub fn with_claim_known_red_budget(mut self, budget: std::time::Duration) -> Self {
        self.claim_known_red_budget = budget;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_fixture_confinement(mut self, confined: bool) -> Self {
        self.stored_mut().base_mut().fixture_confinement = Some(confined);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_env(mut self, env: orbit_common::EnvSnapshot) -> Self {
        let base = self.stored_mut().base_mut();
        base.policy.execution_env_policy = base
            .policy
            .execution_env_policy
            .clone()
            .with_parent_env(&env);
        base.set_test_environment(&env);
        match self.task_pr_forge().with_env(&env) {
            Some(forge) => self.with_task_pr_forge(forge),
            None => self,
        }
    }

    /// Read the browser kit admission checks `ui` tasks against from `home`
    /// rather than the current user's. A fixture composes a host with a kit,
    /// or without one, in a home it controls.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_browser_kit_home(mut self, home: &std::path::Path) -> Self {
        self.browser_kit_home = Some(home.to_path_buf());
        self
    }

    /// Replace the host-signal probe, so a fixture can present a scheduled
    /// shutdown without touching the real `/run` filesystem [ORB-12968].
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_host_signal_probe(mut self, probe: Arc<dyn HostSignalProbe>) -> Self {
        self.host_signals = Arc::new(probe.into());
        self
    }

    /// Replace the forge a terminal task decision closes PRs through, so a
    /// fixture can observe closures without a real repository. Its changes
    /// are recorded as the real forge's are.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_task_pr_forge(mut self, forge: Arc<dyn TaskPrForge>) -> Self {
        let store = self.stored().stores().host_store().clone();
        self.task_pr_forge = Arc::new(super::forge::AuditedTaskPrForge::wrap(forge, store).into());
        self
    }

    /// Replace the resource probe for deterministic pressure/unknown fixtures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_host_resource_probe(mut self, probe: Arc<dyn HostResourceProbe>) -> Self {
        self.host_resources = Arc::new(
            Arc::new(
                HostResourceMonitor::new(probe, self.base().settings().resource_throttle().clone())
                    .with_shared_history(&self.base().global_root()),
            )
            .into(),
        );
        self
    }

    /// Read the host's load from `<proc_root>/{stat,meminfo}` instead of
    /// `/proc`, so a fixture can present a measured host.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_host_load_proc_root(mut self, proc_root: PathBuf) -> Self {
        self.host_load = Arc::new(HostLoadProbe::new(proc_root));
        self
    }

    /// Resource verdict for the host and filesystems used by this workspace.
    /// Admission consumers may consult it; this method changes no run state.
    pub fn host_resource_status(&self) -> HostResourceStatus {
        self.host_resource_monitor()
            .snapshot(&self.base().host_resource_paths())
    }

    /// The profile describing one delivery, and the fallback step that found
    /// it.
    pub fn resource_profile_for(&self, lookup: &ProfileLookup) -> Result<ProfileMatch, OrbitError> {
        Ok(self.resource_profiles()?.lookup(lookup))
    }
}

impl Host {
    /// The forge. Every change it makes is recorded as an effect of the
    /// reserved call making it; an in-memory runtime's forge sends nothing.
    pub fn task_pr_forge(&self) -> &dyn TaskPrForge {
        self.task_pr_forge
            .get_or_init(|| {
                if self.base().is_in_memory() {
                    Arc::new(super::forge::NoTaskPrForge)
                } else {
                    super::forge::AuditedTaskPrForge::wrap(
                        super::forge::default_task_pr_forge(self.base().env()),
                        self.stored().stores().host_store().clone(),
                    )
                }
            })
            .as_ref()
    }

    /// The host shutdown or reboot currently pending, if any. This is the raw
    /// schedule: status surfaces name it however far away it is. Unattended
    /// admission holds only inside [`Base::host_shutdown_hold_minutes`];
    /// in-flight runs are left alone either way.
    pub fn scheduled_host_shutdown(&self) -> Option<ScheduledShutdown> {
        self.host_signals
            .get_or_init(|| {
                if self.base().is_in_memory() {
                    Arc::new(super::signal::FixedHostSignals::none())
                } else {
                    super::signal::default_host_signal_probe()
                }
            })
            .scheduled_shutdown()
    }

    /// The pending shutdown when it is close enough to hold new admissions.
    pub fn host_shutdown_admission_hold(&self) -> Option<ScheduledShutdown> {
        self.host_shutdown_admission_hold_at(Utc::now())
    }

    /// [`Self::host_shutdown_admission_hold`] judged at `now`, so a sweep tick
    /// and a test share one clock.
    pub fn host_shutdown_admission_hold_at(&self, now: DateTime<Utc>) -> Option<ScheduledShutdown> {
        self.scheduled_host_shutdown().filter(|shutdown| {
            shutdown.holds_admission(now, self.base().host_shutdown_hold_minutes())
        })
    }

    /// Whether host pressure holds new admissions now [ORB-13901]. Drains,
    /// pull drains and ship discovery start no new task while it throttles;
    /// running work is never touched. Unknown telemetry fails open.
    pub fn resource_admission(&self) -> ResourceAdmission {
        self.host_resource_monitor()
            .admission(&self.base().host_resource_paths())
    }

    /// Every resource profile on this host, across its workspaces. Built from
    /// the stored delivery minutes and kept, across calls and clones, until a
    /// sampled run finishes, the `[machine.auto_concurrency]` bounds or the
    /// crew-model map change, or a template's `no-diff-expected` tag is edited.
    /// The tag lookup reads the generated task index outside the task-commit
    /// boundary, so a profile read never waits on a held task writer while
    /// the cache's slot is held.
    pub fn resource_profiles(&self) -> Result<Arc<ProfileSet>, OrbitError> {
        let store = self.stored().sqlite_store()?;
        let tasks = self.stored().stores().tasks();
        self.resource_profiles.profiles(
            &store,
            &|task_ids| tasks.observe_task_ids_with_tag(NO_DIFF_EXPECTED_TAG, task_ids),
            self.crew_models(),
            ProfileBounds::from(&self.auto_concurrency_settings()),
            Utc::now(),
        )
    }

    /// The host's core count and memory, as admission's forecast reads them:
    /// what `admit_cpu_percent` and the 75% memory ceiling are shares of.
    /// `None` when the host cannot be read.
    pub fn host_capacity(&self) -> Option<HostCapacity> {
        self.host_load.capacity()
    }

    /// Decide admissions against the host load forecast, serialized with
    /// every other admitter on this host: under the host admission lock,
    /// build the forecast, let `decide` choose, and reserve each task it
    /// admitted, so the next admitter in any process counts it before its run
    /// exists.
    ///
    /// The running set, reservations and baseline are read fresh inside the
    /// lock on every call; profiles come from the profile cache. `decide`
    /// runs while the store is locked for writing: it must only compute over
    /// the forecast, and not call the store, the network or a subprocess.
    pub fn admit_against_forecast<T>(
        &self,
        decide: impl FnOnce(&HostLoadForecast) -> Result<ForecastDecision<T>, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.admit_against_forecast_at(Utc::now(), decide)
    }

    /// [`Self::admit_against_forecast`] as of `now`: the clock delivery ages,
    /// reservation expiry and new reservations are measured on.
    pub fn admit_against_forecast_at<T>(
        &self,
        now: DateTime<Utc>,
        decide: impl FnOnce(&HostLoadForecast) -> Result<ForecastDecision<T>, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.admit_against_forecast_replacing_at(now, &[], decide)
    }

    /// Exchange reservation keys while computing the decision under one host
    /// lock. Returning an error preserves the old reservations.
    pub fn admit_against_forecast_replacing_at<T>(
        &self,
        now: DateTime<Utc>,
        remove: &[(&str, &str)],
        decide: impl FnOnce(&HostLoadForecast) -> Result<ForecastDecision<T>, OrbitError>,
    ) -> Result<T, OrbitError> {
        let profiles = self.resource_profiles()?;
        let horizon = orbit_config::AUTO_CONCURRENCY_HORIZON_CAP_MINUTES;
        let store = self.stored().sqlite_store()?;
        // Any wait for a CPU window happens here, outside the lock.
        self.host_load.prepare();
        let jobs = delivery_jobs();
        let expire_before = now - Duration::minutes(RESERVATION_TTL_MINUTES);
        let resource_minutes_since = now - Duration::minutes(BASELINE_HISTORY_MINUTES);
        store.write(|tx| {
            let repo = tx.admission_load();
            repo.delete_expired_reservations(expire_before)?;
            for (workspace, task) in remove {
                repo.delete_task_reservations(workspace, task)?;
            }
            let reservations = repo.reservations()?;
            let since = reservations.first().map(|first| first.reserved_at);
            let load = AdmissionLoad {
                runs: repo.delivery_runs(&jobs, since)?,
                reservations,
                host_minutes: repo.host_minutes(resource_minutes_since)?,
                run_minutes: repo.run_minutes(resource_minutes_since)?,
            };
            let forecast = build_forecast(
                &load,
                Arc::clone(&profiles),
                self.host_load.measure(now),
                horizon,
                now,
            );
            let decision = decide(&forecast)?;
            let decided: Vec<NewAdmissionReservation> =
                decision.admitted.into_iter().map(new_reservation).collect();
            // A task holds one reservation: this decision's rows replace the
            // ones an earlier decision wrote for the same task, while the
            // rows it writes together (a pending pull's alternatives) stay.
            let mut replaced = BTreeSet::new();
            for reservation in &decided {
                if replaced.insert((&reservation.workspace_id, &reservation.task_id)) {
                    repo.delete_task_reservations(&reservation.workspace_id, &reservation.task_id)?;
                }
            }
            for reservation in &decided {
                repo.put_reservation(reservation, now)?;
            }
            Ok(decision.outcome)
        })
    }

    /// Whether this host's headless browser kit is verified now: installed,
    /// with the smoke test `orbit config browser-kit verify` recorded against the
    /// Playwright version and browser revision it holds. Only then may a `ui`
    /// task start here, and only then does a pull drain declare the kit to
    /// its owner. Filesystem reads only, made on every call, so a kit
    /// installed mid-window counts at the next admission pass.
    pub fn browser_kit_verified(&self) -> bool {
        use orbit_exec::browser_kit::{KitInspection, KitLayout};
        let layout = match &self.browser_kit_home {
            Some(home) => KitLayout::for_home(home),
            None => match self.base().browser_kit_layout() {
                Ok(layout) => layout,
                Err(_) => return false,
            },
        };
        layout.root().is_dir() && KitInspection::inspect(&layout).is_verified()
    }

    /// Shared sampler/evaluator; fresh runtimes recover recent host history too.
    pub fn host_resource_monitor(&self) -> Arc<HostResourceMonitor> {
        Arc::clone(self.host_resources.get_or_init(|| {
            Arc::new(
                HostResourceMonitor::new(
                    super::resource::default_host_resource_probe(),
                    self.base().settings().resource_throttle().clone(),
                )
                .with_shared_history(&self.base().global_root())
                .sampled_in_background(),
            )
        }))
    }

    /// [`Self::resource_profiles`] over the last `window` deliveries of each
    /// key instead of the fixed 50-delivery window, built fresh and never cached, so a
    /// reader comparing windows leaves admission's profiles alone.
    pub fn resource_profiles_over(&self, window: usize) -> Result<Arc<ProfileSet>, OrbitError> {
        let store = self.stored().sqlite_store()?;
        let tasks = self.stored().stores().tasks();
        let mut bounds = ProfileBounds::from(&self.auto_concurrency_settings());
        bounds.window = window.max(1);
        Ok(Arc::new(build_uncached(
            &store,
            &|task_ids| tasks.observe_task_ids_with_tag(NO_DIFF_EXPECTED_TAG, task_ids),
            self.crew_models(),
            bounds,
            Utc::now(),
        )?))
    }

    /// Each configured crew's model by crew name: what a task's assigned
    /// crew looks its crew profile up by.
    fn crew_models(&self) -> std::collections::BTreeMap<String, String> {
        self.admission_crew_settings()
            .crews
            .iter()
            .map(|(name, crew)| (name.clone(), crew.assignment.model.clone()))
            .collect()
    }
}

impl Stored {
    /// The operating systems that count as serving this workspace for
    /// creation-time draws: this host's, when known, plus the recorded OS
    /// of each registered host with durable evidence, scoped to this
    /// workspace, that it pulled here recently — an execution claim in
    /// this workspace's own claim records within the last seven days.
    /// A registered host with no
    /// such claim (it serves only other workspaces, or none) never
    /// counts, and a follower that stops pulling ages out when its last
    /// claim leaves the window. Unreadable claim records leave only this
    /// host's OS, which is exactly the single-host draw behaviour.
    pub fn serving_host_oses(&self) -> std::collections::BTreeSet<orbit_types::task::HostOs> {
        let mut oses = std::collections::BTreeSet::new();
        oses.extend(self.base().host_os);
        if self.base().registered_host_oses.is_empty() {
            return oses;
        }
        let Ok(recent) = self.recently_claiming_machines() else {
            return oses;
        };
        for (machine_id, os) in &self.base().registered_host_oses {
            if recent.contains_key(machine_id) {
                oses.insert(*os);
            }
        }
        oses
    }

    /// Record one drain admission pass's forecast and decisions, for the
    /// forecast accuracy report.
    pub fn record_admission_forecast(
        &self,
        record: &AdmissionForecastRecord,
    ) -> Result<(), OrbitError> {
        self.sqlite_store()?
            .write(|tx| tx.resource_usage().put_forecast(record))
    }

    /// Read a selected cohort of recorded forecasts, bounded above by `report_at`.
    /// That same snapshot determines whether target minutes have fully ended.
    /// This does not reconcile, prune, sample, or change admission settings.
    /// The report's `limiters` are left empty: the drains' pass counters are
    /// joined by the application's `forecast_accuracy_selected`.
    pub fn forecast_accuracy_measured(
        &self,
        mut selection: AccuracySelection,
        report_at: DateTime<Utc>,
    ) -> Result<ForecastAccuracy, OrbitError> {
        if selection.last == Some(0) {
            return Err(OrbitError::InvalidInput(
                "accuracy last must be at least 1".into(),
            ));
        }
        if selection.since > report_at {
            return Err(OrbitError::InvalidInput(
                "accuracy since must not be after report time".into(),
            ));
        }
        if selection
            .drain
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(OrbitError::InvalidInput(
                "accuracy drain must not be empty".into(),
            ));
        }
        if selection
            .mode
            .as_deref()
            .is_some_and(|mode| !matches!(mode, "shadow" | "enforce"))
        {
            return Err(OrbitError::InvalidInput(
                "accuracy mode must be shadow or enforce".into(),
            ));
        }
        let store = self.sqlite_store()?;
        let snapshot = store.read()?;
        let repo = snapshot.resource_usage();
        let mut records = repo.forecasts(selection.since)?;
        records.retain(|record| {
            record.forecast_at <= report_at
                && selection
                    .drain
                    .as_ref()
                    .is_none_or(|run| run == &record.run_id)
                && selection
                    .mode
                    .as_ref()
                    .is_none_or(|mode| mode == &record.mode)
        });
        if let Some(last) = selection.last {
            // Oldest first: keep the newest `last`, and say how far back
            // they reach, so the drains the limiters join match them.
            records.drain(..records.len().saturating_sub(last));
            let oldest = records
                .first()
                .map_or(report_at, |record| record.forecast_at);
            selection.since = selection.since.max(oldest);
        }
        let (minutes, deliveries) = match records.first() {
            Some(first) => {
                let lower = first.forecast_at - Duration::minutes(1);
                let jobs = delivery_jobs();
                (
                    repo.host_minutes(lower)?,
                    repo.delivery_runs_overlapping(&jobs, lower, report_at)?,
                )
            }
            None => (Vec::new(), Vec::new()),
        };
        let covered_since = records
            .iter()
            .filter_map(|record| record.covered_deliveries.as_ref())
            .flatten()
            .map(|delivery| delivery.admitted_at)
            .min();
        let resources = covered_since
            .map(|since| repo.delivery_runs(since))
            .transpose()?
            .unwrap_or_default();
        let report = forecast_accuracy(
            &records,
            &minutes,
            &deliveries,
            &resources,
            selection,
            report_at,
        );
        Ok(report)
    }

    /// Delete capacity under the host lock without sampling load or profiles.
    pub fn release_admission_reservations(
        &self,
        remove: &[(&str, &str)],
    ) -> Result<(), OrbitError> {
        let expire_before = Utc::now() - Duration::minutes(RESERVATION_TTL_MINUTES);
        self.sqlite_store()?.write(|tx| {
            let repo = tx.admission_load();
            repo.delete_expired_reservations(expire_before)?;
            for (workspace, task) in remove {
                repo.delete_task_reservations(workspace, task)?;
            }
            Ok(())
        })
    }

    /// Which registered hosts run one of `wanted`, and whether each is
    /// pulling here: `no registered host runs macos`, or `registered macos
    /// host(s): mac-mini pulling (claimed here within 7 days), mbp not
    /// pulling (no claim here within 7 days)`. Pulling is the same claim
    /// evidence [`Stored::serving_host_oses`] counts, not a live heartbeat.
    /// Unreadable records leave the registered hosts' pulling status unknown.
    /// `None` when `wanted` is empty.
    pub fn host_os_fleet_note(
        &self,
        wanted: &std::collections::BTreeSet<orbit_types::task::HostOs>,
    ) -> Option<String> {
        if wanted.is_empty() {
            return None;
        }
        let names = wanted
            .iter()
            .map(|os| os.as_str())
            .collect::<Vec<_>>()
            .join(" or ");
        let matching = self
            .base()
            .registered_host_oses
            .iter()
            .filter(|(_, os)| wanted.contains(os))
            .collect::<Vec<_>>();
        if matching.is_empty() {
            return Some(format!("no registered host runs {names}"));
        }
        let recent = self.recently_claiming_machines();
        let days = SERVING_CLAIM_EVIDENCE_DAYS;
        let hosts = matching
            .into_iter()
            .map(|(machine_id, _)| match &recent {
                Err(_) => format!("{machine_id} (claim records unreadable)"),
                Ok(recent) => match recent.get(machine_id) {
                    Some(name) => format!(
                        "{} pulling (claimed here within {days} days)",
                        name.as_deref().unwrap_or(machine_id)
                    ),
                    None => format!("{machine_id} not pulling (no claim here within {days} days)"),
                },
            })
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!("registered {names} host(s): {hosts}"))
    }

    /// Machines with an execution claim in this workspace created or
    /// updated within [`SERVING_CLAIM_EVIDENCE_DAYS`], by machine id, with
    /// the name the claim recorded. Propagate unreadable records so callers
    /// can distinguish missing evidence from an unsuccessful inspection.
    fn recently_claiming_machines(
        &self,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>, OrbitError> {
        let cutoff = Utc::now() - Duration::days(SERVING_CLAIM_EVIDENCE_DAYS);
        let claims = self.stores().tasks().inspect_execution_claims()?;
        let mut recent = std::collections::BTreeMap::new();
        for claim in claims.iter().filter(|claim| {
            [&claim.updated_at, &claim.created_at]
                .into_iter()
                .filter_map(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
                .any(|stamp| stamp.with_timezone(&Utc) >= cutoff)
        }) {
            let location = &claim.claim.executed_on;
            let name = recent
                .entry(location.machine_id.clone())
                .or_insert_with(|| None);
            if name.is_none() {
                name.clone_from(&location.machine_name);
            }
        }
        Ok(recent)
    }
}

impl Base {
    /// Where a dispatch from this workspace would launch an executor's
    /// `program` from, or `None` when it would fail to find it. Uses the same
    /// lookup as dispatch (`PATH`, conventional home bins, system prefixes).
    pub fn locate_provider_launcher(&self, program: &str) -> Option<std::path::PathBuf> {
        orbit_engine::activity_job::cli_runner::locate_provider_launcher(
            self.env(),
            program,
            Some(&self.paths().repo_root),
        )
    }

    /// The shutdown-hold horizon, in minutes.
    pub fn host_shutdown_hold_minutes(&self) -> u32 {
        self.settings().host_shutdown_hold_minutes()
    }

    /// The starvation guard's `(max wait minutes, stuck passes)`.
    pub fn auto_concurrency_head_guard(&self) -> (u32, u32) {
        self.settings().auto_concurrency_head_guard()
    }

    fn host_resource_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![
            self.paths().repo_root.clone(),
            self.shared_root().join("state/worktrees"),
            self.global_root(),
        ];
        paths.sort();
        paths.dedup();
        paths
    }
}

fn new_reservation(admitted: AdmissionReservationRequest) -> NewAdmissionReservation {
    NewAdmissionReservation {
        workspace_id: admitted.lookup.workspace_id,
        task_id: admitted.task_id,
        work_class: admitted.lookup.work_class,
        complexity: admitted.lookup.complexity,
        base_class: admitted.lookup.base_class.as_str().to_string(),
    }
}
