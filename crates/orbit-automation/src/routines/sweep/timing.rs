//! Where one sweep pass spends its time, and the one line that says so.

use orbit_common::fs::lock_wait;
use orbit_common::process::cpu::process_cpu_time;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

/// A step below this wall time is added up as [`OTHER_STEP`].
const FOLDED_BELOW_MS: u64 = 100;

/// The step that adds up every step too short to name.
const OTHER_STEP: &str = "other";

/// Longest workspace name the line repeats, so the line stays under 1 KB.
const LINE_NAME_BYTES: usize = 32;

/// One step of a sweep pass, declared in the order a pass reaches them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SweepStep {
    /// Log rotation, the sweep lock, the scheduler store and the cadence.
    Setup,
    /// Opening the host's workspaces.
    Discovery,
    /// Loading routine definitions and checking peer name collisions.
    RoutineCollection,
    /// Delivering recorded pull settlements.
    PullSettlements,
    /// Loading the clock environment file.
    ClockEnv,
    /// Refreshing direct provider usage readings.
    ProviderUsage,
    /// Settling tasks whose pull request merged outside Orbit.
    ExternalMerges,
    /// Landing delivered pull requests nobody else will finish.
    AutoLanding,
    /// Withdrawing act requests that lost their target to a terminal transition.
    ActWithdrawal,
    /// Labelling pull requests that wait only for a person's approval.
    ApprovalLabels,
    /// Closing fleet notices whose linked task is done.
    NoticeClosure,
    /// Ending resident mandates past their deadline.
    MandateExpiry,
    /// Dispatching authorized owner landings.
    LandingDispatch,
    /// Settling open routine fires against their runs.
    SettleFires,
    /// Evaluating and firing routines.
    Routines,
    /// Running each workspace's auto-task scheduler.
    AutoTasks,
    /// Resuming runs an upgrade interrupted.
    UpgradeResume,
    /// The standing drain keeper.
    DrainKeeper,
    /// The resident shift keeper.
    ResidentKeeper,
    /// Resuming runs the forge held.
    ForgeHeldRuns,
    /// Waking parked job runs.
    ParkedRuns,
    /// The blocked-task recovery backstop.
    BlockedRecovery,
    /// Fulfilling missing review evidence.
    ReviewEvidence,
    /// Submitting the due backlog forecast run.
    BacklogForecast,
    /// Re-checking baseline-red holds.
    BaselineHolds,
}

impl SweepStep {
    /// Every step, in pass order.
    pub const ALL: [Self; 25] = [
        Self::Setup,
        Self::Discovery,
        Self::RoutineCollection,
        Self::PullSettlements,
        Self::ClockEnv,
        Self::ProviderUsage,
        Self::ExternalMerges,
        Self::AutoLanding,
        Self::ActWithdrawal,
        Self::ApprovalLabels,
        Self::NoticeClosure,
        Self::MandateExpiry,
        Self::LandingDispatch,
        Self::SettleFires,
        Self::Routines,
        Self::AutoTasks,
        Self::UpgradeResume,
        Self::DrainKeeper,
        Self::ResidentKeeper,
        Self::ForgeHeldRuns,
        Self::ParkedRuns,
        Self::BlockedRecovery,
        Self::ReviewEvidence,
        Self::BacklogForecast,
        Self::BaselineHolds,
    ];

    /// The step's fixed name in the line and in machine output.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Discovery => "discovery",
            Self::RoutineCollection => "routine_collection",
            Self::PullSettlements => "pull_settlements",
            Self::ClockEnv => "clock_env",
            Self::ProviderUsage => "provider_usage",
            Self::ExternalMerges => "external_merges",
            Self::AutoLanding => "auto_landing",
            Self::ActWithdrawal => "act_withdrawal",
            Self::ApprovalLabels => "approval_labels",
            Self::NoticeClosure => "notice_closure",
            Self::MandateExpiry => "mandate_expiry",
            Self::LandingDispatch => "landing_dispatch",
            Self::SettleFires => "settle_fires",
            Self::Routines => "routines",
            Self::AutoTasks => "auto_tasks",
            Self::UpgradeResume => "upgrade_resume",
            Self::DrainKeeper => "drain_keeper",
            Self::ResidentKeeper => "resident_keeper",
            Self::ForgeHeldRuns => "forge_held_runs",
            Self::ParkedRuns => "parked_runs",
            Self::BlockedRecovery => "blocked_recovery",
            Self::ReviewEvidence => "review_evidence",
            Self::BacklogForecast => "backlog_forecast",
            Self::BaselineHolds => "baseline_holds",
        }
    }
}

/// Where one sweep pass spent its time. Its `Display` form is the pass's
/// timing line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PassTiming {
    /// Wall time of the whole pass.
    pub wall_ms: u64,
    /// CPU time the process and its reaped children used during the pass.
    pub cpu_ms: u64,
    /// Time the pass's thread waited to acquire locks.
    pub lock_wait_ms: u64,
    /// Time the pass's thread spent creating and deleting holder records.
    pub lock_records_ms: u64,
    /// Workspaces the pass deadline left work of for the next pass.
    pub deferred_workspaces: usize,
    /// The workspace whose steps, routines included, took longest in total.
    pub slowest_workspace: Option<SlowestWorkspace>,
    /// The single longest step, within one workspace where it has one.
    pub slowest_step: Option<SlowestStep>,
    /// Steps in pass order, with the short ones added up as `other` at the end.
    pub steps: Vec<StepTiming>,
}

impl fmt::Display for PassTiming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "clock tick timing: {}s wall, {}s cpu, {}s lock wait, {}s lock records; {} deferred; \
             slowest workspace ",
            Seconds(self.wall_ms),
            Seconds(self.cpu_ms),
            Seconds(self.lock_wait_ms),
            Seconds(self.lock_records_ms),
            self.deferred_workspaces,
        )?;
        match &self.slowest_workspace {
            Some(slowest) => write!(
                f,
                "{} {}s",
                line_name(&slowest.workspace),
                Seconds(slowest.wall_ms)
            )?,
            None => f.write_str("none")?,
        }
        f.write_str("; slowest step ")?;
        match &self.slowest_step {
            Some(slowest) => {
                f.write_str(slowest.step)?;
                if let Some(workspace) = &slowest.workspace {
                    write!(f, " in {}", line_name(workspace))?;
                }
                write!(f, " {}s", Seconds(slowest.wall_ms))?;
            }
            None => f.write_str("none")?,
        }
        f.write_str("; steps wall/cpu:")?;
        if self.steps.is_empty() {
            return f.write_str(" none");
        }
        for (index, step) in self.steps.iter().enumerate() {
            let separator = if index == 0 { "" } else { "," };
            write!(
                f,
                "{separator} {} {}/{}",
                step.step,
                Seconds(step.wall_ms),
                Seconds(step.cpu_ms)
            )?;
        }
        Ok(())
    }
}

/// The workspace a pass spent the most time on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowestWorkspace {
    /// Workspace name.
    pub workspace: String,
    /// Wall time of all its steps.
    pub wall_ms: u64,
}

/// The longest step of a pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowestStep {
    /// The step's fixed name.
    pub step: &'static str,
    /// The workspace it ran for; `None` for a host-wide step.
    pub workspace: Option<String>,
    /// Its wall time.
    pub wall_ms: u64,
}

/// One step's total across the pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepTiming {
    /// The step's fixed name, or `other`.
    pub step: &'static str,
    /// Wall time.
    pub wall_ms: u64,
    /// CPU time of the process and the children it reaped meanwhile.
    pub cpu_ms: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Cost {
    wall: Duration,
    cpu: Duration,
}

impl Cost {
    fn add(&mut self, other: Self) {
        self.wall += other.wall;
        self.cpu += other.cpu;
    }
}

/// Collects one pass's step times. It only observes: nothing a pass decides
/// reads it.
#[derive(Debug)]
pub struct PassTimer {
    started: Instant,
    cpu_started: Duration,
    cells: BTreeMap<(SweepStep, Option<String>), Cost>,
    lock_wait_ms: u64,
    lock_records_ms: u64,
}

impl PassTimer {
    /// Start timing a pass now.
    #[must_use]
    pub fn start() -> Self {
        Self {
            started: Instant::now(),
            cpu_started: process_cpu_time(),
            cells: BTreeMap::new(),
            lock_wait_ms: 0,
            lock_records_ms: 0,
        }
    }

    /// The pass's timing as of now.
    #[must_use]
    pub fn timing(&self, deferred_workspaces: usize) -> PassTiming {
        let mut steps: BTreeMap<SweepStep, Cost> = BTreeMap::new();
        let mut workspaces: BTreeMap<&str, Duration> = BTreeMap::new();
        for ((step, workspace), cost) in &self.cells {
            steps.entry(*step).or_default().add(*cost);
            if let Some(workspace) = workspace {
                *workspaces.entry(workspace).or_default() += cost.wall;
            }
        }

        let mut named = Vec::new();
        let mut other: Option<Cost> = None;
        for (step, cost) in steps {
            if millis(cost.wall) < FOLDED_BELOW_MS {
                other.get_or_insert_default().add(cost);
            } else {
                named.push(step_timing(step.name(), cost));
            }
        }
        named.extend(other.map(|cost| step_timing(OTHER_STEP, cost)));

        PassTiming {
            wall_ms: millis(self.started.elapsed()),
            cpu_ms: millis(process_cpu_time().saturating_sub(self.cpu_started)),
            lock_wait_ms: self.lock_wait_ms,
            lock_records_ms: self.lock_records_ms,
            deferred_workspaces,
            slowest_workspace: workspaces.into_iter().max_by_key(|(_, wall)| *wall).map(
                |(workspace, wall)| SlowestWorkspace {
                    workspace: workspace.to_string(),
                    wall_ms: millis(wall),
                },
            ),
            slowest_step: self.cells.iter().max_by_key(|(_, cost)| cost.wall).map(
                |((step, workspace), cost)| SlowestStep {
                    step: step.name(),
                    workspace: workspace.clone(),
                    wall_ms: millis(cost.wall),
                },
            ),
            steps: named,
        }
    }

    /// Time `step`, for `workspace` when it runs for one, until the returned
    /// guard drops.
    pub fn step(&mut self, step: SweepStep, workspace: Option<&str>) -> StepGuard<'_> {
        StepGuard {
            timer: self,
            key: (step, workspace.map(str::to_owned)),
            started: Instant::now(),
            cpu_started: process_cpu_time(),
        }
    }

    /// Run `op` as one timed step.
    pub fn time<T>(
        &mut self,
        step: SweepStep,
        workspace: Option<&str>,
        op: impl FnOnce() -> T,
    ) -> T {
        let _step = self.step(step, workspace);
        op()
    }

    /// Run `op`, counting the lock waits and holder records of this thread.
    pub fn count_lock_time<T>(&mut self, op: impl FnOnce(&mut Self) -> T) -> T {
        let ((value, records_ms), wait_ms) =
            lock_wait::measure(|| lock_wait::measure_holder_records(|| op(self)));
        self.lock_wait_ms = self.lock_wait_ms.saturating_add(wait_ms);
        self.lock_records_ms = self.lock_records_ms.saturating_add(records_ms);
        value
    }
}

/// An open step; dropping it records the time.
#[must_use = "the step is timed until the guard is dropped"]
pub struct StepGuard<'a> {
    timer: &'a mut PassTimer,
    key: (SweepStep, Option<String>),
    started: Instant,
    cpu_started: Duration,
}

impl Drop for StepGuard<'_> {
    fn drop(&mut self) {
        let cost = Cost {
            wall: self.started.elapsed(),
            cpu: process_cpu_time().saturating_sub(self.cpu_started),
        };
        let key = (self.key.0, self.key.1.take());
        self.timer.cells.entry(key).or_default().add(cost);
    }
}

/// Milliseconds shown as seconds with one decimal.
struct Seconds(u64);

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = self.0.saturating_add(50) / 100;
        write!(f, "{}.{}", tenths / 10, tenths % 10)
    }
}

fn line_name(name: &str) -> &str {
    let mut end = name.len().min(LINE_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn step_timing(step: &'static str, cost: Cost) -> StepTiming {
    StepTiming {
        step,
        wall_ms: millis(cost.wall),
        cpu_ms: millis(cost.cpu),
    }
}

pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
