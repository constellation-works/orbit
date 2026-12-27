//! What a drain start, a ship submission or a job start reports while it still
//! proceeds.
//!
//! None of these refuses the submission. Each one names a condition the run
//! would otherwise hit without a sign: a host throttle holding its waves
//! [ORB-13901], a validation environment that may not find the user's
//! toolchain [ORB-13987], backlog only a host of another OS can start, an
//! `execution.env.pass` variable or `[crews.<name>] env` source the launching
//! environment does not hold [ORB-14777], a workspace whose task pilot is not
//! enabled on this machine, or a host that runs no required validation. CLI,
//! MCP and the dashboard all render the same [`SubmissionNotices`].

use orbit_types::task::TaskPilotState;
use orbit_types::workflow::ResourceThrottle;
use serde_json::{Value, json};

use crate::app::port::JobAutomation;
use crate::app::port::JobDrain;
use crate::app::run::{JobAutomationPort, JobDrainPort};
use crate::app::task;
use crate::runtime::Run;

/// The one line a multi-slot local drain prints at start while the task
/// pilot is off.
const TASK_PILOT_OFF_NOTE: &str = "Task pilot is off: backlog tasks with no context files \
     run beside other work without file locks.";

/// The submission the notices describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionKind {
    /// A local backlog drain (`orbit run auto`).
    Drain,
    /// A replica's pull drain (`orbit run auto --pull`). The owner orders
    /// its work, so this host's backlog is not reported.
    PullDrain,
    /// A ship run. `explicit` when it names its tasks: discovery is refused
    /// while the host is throttled, so only an explicit selection warns.
    Ship { explicit: bool },
    /// A catalog or direct-path job start. Carries only missing-environment
    /// warnings (`execution.env.pass` and `[crews.<name>] env`).
    Job,
}

impl SubmissionKind {
    const fn is_drain(self) -> bool {
        matches!(self, Self::Drain | Self::PullDrain)
    }
}

/// The warnings and notes one submission carries.
#[derive(Debug, Clone, PartialEq)]
pub struct SubmissionNotices {
    kind: SubmissionKind,
    /// Host pressure holding new admissions.
    pub resource_throttle: Option<ResourceThrottle>,
    /// Why required validation may not find the user's toolchain.
    pub validation_env_warning: Option<String>,
    /// Backlog tasks that need a host of another OS. Local drains only.
    pub host_os_backlog_warning: Option<String>,
    /// The `execution.env.pass` names this environment does not hold.
    pub unset_env_pass_warning: Option<String>,
    /// Crews whose `[crews.<name>] env` sources this environment does not
    /// hold; drains exclude them and their activities are refused.
    pub unset_crew_env_warning: Option<String>,
    /// Claude crews a drain here excludes for want of a worker credential
    /// [ORB-16663]. Drains only.
    pub claude_worker_credential_warning: Option<String>,
    /// That no task pilot prepares this workspace's tasks on this machine.
    /// Local drains only: a pull drain's owner prepares its work.
    pub task_pilot_warning: Option<String>,
    /// That this host declares no required validation commands. Drains only.
    pub required_validation_note: Option<String>,
    /// macOS polling containment, or its explicit disablement.
    pub worker_containment_note: Option<String>,
    /// That no task pilot is enabled, so a multi-slot drain runs backlog
    /// tasks with no context files beside other work. Local drains of more
    /// than one slot only; see [`Self::note_task_pilot_off`].
    pub task_pilot_off_note: Option<String>,
}

impl SubmissionNotices {
    /// Every warning, one sentence each, in display order.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        self.resource_throttle
            .as_ref()
            .map(ResourceThrottle::hold_reason)
            .into_iter()
            .chain(self.validation_env_warning.clone())
            .chain(self.host_os_backlog_warning.clone())
            .chain(self.unset_env_pass_warning.clone())
            .chain(self.unset_crew_env_warning.clone())
            .chain(self.claude_worker_credential_warning.clone())
            .chain(self.task_pilot_warning.clone())
            .collect()
    }

    /// Informational notes; they never describe a problem.
    #[must_use]
    pub fn notes(&self) -> Vec<String> {
        self.required_validation_note
            .clone()
            .into_iter()
            .chain(self.worker_containment_note.clone())
            .chain(self.task_pilot_off_note.clone())
            .collect()
    }

    /// Add the notices to a JSON object map: `warning` and `note` (one per
    /// line), plus the structured `validation_env_warning` and, for a drain,
    /// `resource_throttle`. Absent notices add no key.
    pub fn insert_into_map(&self, receipt: &mut serde_json::Map<String, Value>) {
        if self.kind.is_drain()
            && let Some(throttle) = &self.resource_throttle
        {
            receipt.insert("resource_throttle".into(), json!(throttle));
        }
        if let Some(warning) = &self.validation_env_warning {
            receipt.insert("validation_env_warning".into(), json!(warning));
        }
        let warnings = self.warnings();
        if !warnings.is_empty() {
            receipt.insert("warning".into(), json!(warnings.join("\n")));
        }
        let notes = self.notes();
        if !notes.is_empty() {
            receipt.insert("note".into(), json!(notes.join("\n")));
        }
    }

    /// Add the notices to a JSON submission receipt: `warning` and `note`
    /// (one per line), plus the structured `validation_env_warning` and, for
    /// a drain, `resource_throttle`. Absent notices add no key.
    pub fn insert_into(&self, receipt: &mut Value) {
        if let Some(map) = receipt.as_object_mut() {
            self.insert_into_map(map);
        }
    }

    /// Note that the task pilot is off for a local drain that admits up to
    /// `slots` tasks at once. A single-slot drain, a pull drain and a
    /// workspace with a pilot enabled add nothing.
    pub fn note_task_pilot_off(&mut self, pilot: TaskPilotState, slots: u64) {
        if self.kind == SubmissionKind::Drain && slots > 1 && pilot == TaskPilotState::Off {
            self.task_pilot_off_note = Some(TASK_PILOT_OFF_NOTE.to_string());
        }
    }
}

/// The notices for a submission of `kind` this runtime just accepted.
pub fn submission_notices(rt: &Run, kind: SubmissionKind) -> SubmissionNotices {
    let throttled = match kind {
        SubmissionKind::Ship { explicit } => explicit,
        SubmissionKind::Drain | SubmissionKind::PullDrain => true,
        SubmissionKind::Job => false,
    };
    let on_macos = crate::runtime::host_os(rt.base()) == Some(orbit_types::task::HostOs::Macos);
    let worker_containment_note = (kind != SubmissionKind::Job && on_macos).then(|| {
        if rt.base().settings().worker_containment().is_enabled() {
            "Worker containment: watchdog (1s polling), without kernel enforcement; strict requires kernel containment."
                .to_string()
        } else {
            "Worker containment: off; no watchdog or kernel limits.".to_string()
        }
    });
    SubmissionNotices {
        kind,
        resource_throttle: throttled
            .then(|| JobDrain(rt).admission_throttle())
            .flatten(),
        validation_env_warning: (kind != SubmissionKind::Job)
            .then(|| rt.base().validation_env_preflight_warning())
            .flatten(),
        host_os_backlog_warning: (kind == SubmissionKind::Drain)
            .then(|| task::host_os_backlog_warning(rt))
            .flatten(),
        unset_env_pass_warning: rt.base().unset_env_pass_warning(),
        unset_crew_env_warning: super::claude_credential::unset_crew_env_warning(rt),
        claude_worker_credential_warning: kind
            .is_drain()
            .then(|| super::claude_credential::claude_worker_credential_warning(rt))
            .flatten(),
        task_pilot_warning: (kind == SubmissionKind::Drain)
            .then(|| JobAutomation(rt).pilot_routine_warning())
            .flatten(),
        required_validation_note: kind
            .is_drain()
            .then(|| rt.base().required_validation_note())
            .flatten(),
        worker_containment_note,
        task_pilot_off_note: None,
    }
}
