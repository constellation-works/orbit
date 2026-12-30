use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{
    NO_DRAIN_TAG, TAGS_CHANGED_EVENT, TaskDecision, TaskError, TaskEventRowV2, normalize_task_tags,
};

pub const HOLD_SET_EVENT: &str = "hold_set";

pub const HOLD_RELEASED_EVENT: &str = "hold_released";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskHoldText {
    pub reason: String,
    pub until: String,
}

impl TaskHoldText {
    pub fn validate(&self) -> Result<(), TaskError> {
        for (field, text) in [("reason", &self.reason), ("until", &self.until)] {
            if text.trim().is_empty()
                || text.chars().count() > 240
                || text
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
            {
                return Err(TaskError::Invalid(format!(
                    "hold.{field} must be 1 to 240 characters of single-line text"
                )));
            }
        }
        Ok(())
    }

    /// The event uses the existing string note slot so older bundle readers
    /// can keep reading and writing tasks with holds.
    pub fn event_note(&self) -> String {
        serde_json::json!({"reason": self.reason, "until": self.until}).to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskHoldInput {
    Set(TaskHoldText),
    Release,
}

impl TaskHoldInput {
    /// Resolve the tag edit this hold implies, preserving unrelated tags.
    /// An explicit replacement must agree with the hold input.
    pub fn resolve_tags(
        &self,
        supplied: Option<Vec<String>>,
        current: &[String],
    ) -> Result<Option<Vec<String>>, TaskError> {
        let setting = matches!(self, Self::Set(_));
        if let Some(tags) = supplied {
            let tags = normalize_task_tags(tags);
            if has_hold_tag(&tags) != setting {
                return Err(TaskError::Invalid(if setting {
                    "hold requires no-drain in an explicit tags list".into()
                } else {
                    "hold release conflicts with no-drain in tags".into()
                }));
            }
            return Ok(Some(tags));
        }
        if has_hold_tag(current) == setting {
            return Ok(None);
        }
        let mut tags = current.to_vec();
        if setting {
            tags.push(NO_DRAIN_TAG.into());
        } else {
            tags.retain(|tag| tag != NO_DRAIN_TAG);
        }
        Ok(Some(tags))
    }
}

/// A recorded hold with the provenance of its latest set or replacement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskHold {
    pub reason: String,
    pub until: String,
    pub set_by: String,
    pub set_at: DateTime<Utc>,
}

impl TaskHold {
    /// Replay the newest relevant event. Legacy writers can remove and
    /// re-add the tag, so a tag transition also ends the previous hold.
    pub fn from_events(tags: &[String], events: &[TaskEventRowV2]) -> Option<Self> {
        if !has_hold_tag(tags) {
            return None;
        }
        for event in events.iter().rev() {
            match event.event_type.as_str() {
                HOLD_SET_EVENT => {
                    // A hold nobody can read is still a hold.
                    let text = event
                        .note
                        .as_deref()
                        .and_then(|note| serde_json::from_str::<TaskHoldText>(note).ok())
                        .filter(|text| text.validate().is_ok())
                        .unwrap_or_else(|| TaskHoldText {
                            reason: "The recorded reason cannot be read".into(),
                            until: "Someone releases the hold or sets it again".into(),
                        });
                    return Some(Self {
                        reason: text.reason,
                        until: text.until,
                        set_by: event.by.clone(),
                        set_at: event.at,
                    });
                }
                HOLD_RELEASED_EVENT => return None,
                TAGS_CHANGED_EVENT => {
                    if let Some(TaskDecision::TagsChanged(change)) = &event.decision
                        && !(has_hold_tag(&change.previous) && has_hold_tag(&change.tags))
                    {
                        return None;
                    }
                }
                _ => {}
            }
        }
        None
    }
}

fn has_hold_tag(tags: &[String]) -> bool {
    tags.iter().any(|tag| tag == NO_DRAIN_TAG)
}
