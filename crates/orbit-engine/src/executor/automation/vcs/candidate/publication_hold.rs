//! Hold a published candidate while GitHub quota keeps its pull request unread.
//!
//! An unanswered read says nothing about the pull request's identity, and the
//! quota refills by itself. The run therefore waits inside its step until the
//! recorded reset: its admission stays live, the pushed head stays published
//! and no recovery attempt is spent. The caller repeats every identity check
//! after each wait, before it may write.

use chrono::Utc;
use orbit_common::{OrbitError, ProviderReadThrottle};
use orbit_types::task::TaskComment;
use orbit_types::workflow::{DeliveryRefusal, SourceRepairBinding};
use serde_json::{Value, json};
use std::time::Duration;

use crate::context::retry_wait::fixed_wait;
use crate::context::{RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::read_throttle::{ReadNotBefore, read_not_before, rfc3339_ms};
use crate::executor::automation::vcs::commit::handoff::{
    FAILED_HANDOFF_ACTOR, HandoffContext, ensure_executing_run_not_terminal,
};
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;

/// Total wait one step may take. GitHub's quota windows last an hour, so this
/// outlasts a whole one, as a claimed leaf's push retry window does.
const MAX_HOLD_MS: u64 = 2 * 60 * 60 * 1000;

/// The waits one publication step has taken for unread pull requests.
pub(in crate::executor::automation::vcs) struct ReadHold {
    executing_run: Option<String>,
    waits: u64,
    waited_ms: u64,
}

impl ReadHold {
    /// `input` names the executing run, which must still be live after a wait.
    pub(in crate::executor::automation::vcs) fn new(input: &Value) -> Self {
        Self {
            executing_run: input_string_field(input, "run_id"),
            waits: 0,
            waited_ms: 0,
        }
    }

    /// The wait a failed read earns, or `None` when GitHub quota did not
    /// refuse it.
    pub(super) fn plan(&self, error: &OrbitError) -> Result<Option<Pause>, OrbitError> {
        let Some(throttle) = error
            .private_vcs_failure()
            .and_then(|failure| failure.read_throttle.clone())
        else {
            return Ok(None);
        };
        let now = now_ms()?;
        let attempt = self.waits.saturating_add(1);
        let mut not_before = read_not_before(&throttle, now, attempt);
        // A read still refused after its named reset must not repeat at once:
        // a stale reset would turn the hold into a tight loop.
        if self.waits > 0 {
            let backoff = read_not_before(&ProviderReadThrottle::default(), now, self.waits);
            if backoff.at_ms > not_before.at_ms {
                not_before = backoff;
            }
        }
        let delay_ms = not_before.at_ms.saturating_sub(now);
        Ok(Some(Pause {
            throttle,
            attempt,
            delay_ms,
            not_before,
            fits: self.waited_ms.saturating_add(delay_ms) <= MAX_HOLD_MS,
        }))
    }

    /// Wait out `pause`, or end the run `held` when it does not fit. The
    /// caller must repeat every publication check before it writes.
    pub(super) fn wait<H: RunLifecycle + ?Sized>(
        &mut self,
        host: &H,
        context: &HandoffContext,
        binding: &SourceRepairBinding,
        pause: &Pause,
    ) -> Result<(), OrbitError> {
        let statement = pause.statement(binding);
        if !pause.fits {
            return Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message: format!(
                    "{statement}; that is past the {} minutes this step may wait, so the run is \
                     held; the pushed head is kept and the pull request was not changed",
                    MAX_HOLD_MS / 60_000
                ),
            });
        }
        tracing::warn!(
            pull_request = %binding.pull_request,
            attempt = pause.attempt,
            delay_ms = pause.delay_ms,
            "holding publication until GitHub quota resets"
        );
        record_hold(host, context, &statement);
        self.waits = pause.attempt;
        self.waited_ms = self.waited_ms.saturating_add(pause.delay_ms);
        fixed_wait(Duration::from_millis(pause.delay_ms));
        if let Some(run) = &self.executing_run {
            ensure_executing_run_not_terminal(host, run, "pr_open")?;
        }
        Ok(())
    }

    /// Wait when GitHub quota refused the read behind `error`; hand any other
    /// error back.
    pub(in crate::executor::automation::vcs) fn wait_for<H: RunLifecycle + ?Sized>(
        &mut self,
        host: &H,
        context: &HandoffContext,
        binding: &SourceRepairBinding,
        error: OrbitError,
    ) -> Result<(), OrbitError> {
        match self.plan(&error)? {
            Some(pause) => self.wait(host, context, binding, &pause),
            None => Err(error),
        }
    }
}

/// One planned wait. `fits` is false when it would pass [`MAX_HOLD_MS`].
pub(super) struct Pause {
    throttle: ProviderReadThrottle,
    attempt: u64,
    delay_ms: u64,
    not_before: ReadNotBefore,
    pub(super) fits: bool,
}

impl Pause {
    pub(super) fn evidence(&self) -> Value {
        json!({
            "resource": self.throttle.resource,
            "reset_epoch_seconds": self.throttle.reset_epoch_seconds,
            "retry_after_seconds": self.throttle.retry_after_seconds,
            "not_before": rfc3339_ms(self.not_before.at_ms),
            "attempt": self.attempt,
            "delay_ms": self.delay_ms,
            "max_hold_ms": MAX_HOLD_MS,
        })
    }

    /// That the pull request could not be read, why, and when reads resume.
    fn statement(&self, binding: &SourceRepairBinding) -> String {
        let resource = self
            .throttle
            .resource
            .as_deref()
            .map(|resource| format!(" `{resource}`"))
            .unwrap_or_default();
        let at = rfc3339_ms(self.not_before.at_ms);
        let resume = if self.not_before.provider_named {
            format!("reads resume at {at}")
        } else {
            format!("GitHub named no reset, so the next read is at {at}")
        };
        format!(
            "Pull request #{} could not be read because the GitHub{resource} API quota is used \
             up; {resume}",
            binding.pull_request
        )
    }
}

/// Tell the task's readers once per batch why its publication is waiting.
/// Best effort: a comment that cannot be written must not end the hold.
fn record_hold<H: RunLifecycle + ?Sized>(host: &H, context: &HandoffContext, statement: &str) {
    let operation_id = format!("pr-read-hold:{}", context.batch_id);
    let message = format!(
        "{statement}. The run waits and then continues from the pushed head; the pull request is \
         not changed until every identity check passes."
    );
    for task in &context.tasks {
        let recorded = host.get_task_comments(&task.id).and_then(|comments| {
            if comments
                .iter()
                .any(|comment| comment.operation_id.as_deref() == Some(operation_id.as_str()))
            {
                return Ok(());
            }
            host.apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: FAILED_HANDOFF_ACTOR.to_string(),
                        message: message.clone(),
                        operation_id: Some(operation_id.clone()),
                    }],
                    ..TaskAutomationUpdate::default()
                },
            )
        });
        if let Err(error) = recorded {
            tracing::warn!(task = %task.id, %error, "publication hold comment was not recorded");
        }
    }
}
