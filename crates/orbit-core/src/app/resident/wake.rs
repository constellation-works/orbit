//! Resident wake observations and their legacy grant and digest encoding.

use chrono::{DateTime, Utc};
use orbit_types::identity::OrbitId;
use orbit_types::task::{DecisionRequest, DecisionRequestState, TaskStatus};
use orbit_types::workflow::ResidentWakeItems;
use std::collections::BTreeMap;

pub(super) const CONDITION_BASELINE_EVENT: &str = "resident_condition_baseline";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ResidentWakeItemKey {
    Mandate,
    Authority,
    Assignment,
    Watch,
    Comments,
    Notices,
    /// Qualifying attention at the last sweep read. Never a wake item on its
    /// own: only a sweep coinciding with the heartbeat compares it.
    Attention,
    /// One qualifying attention condition (`attention:<kind>:<subject>`) that
    /// stood for the hold, valued by the item's fingerprint.
    AttentionCondition {
        kind: String,
        subject: String,
    },
    Notice(OrbitId),
    ShiftAnswers(String),
    AddressedDecisions(String),
    Task(OrbitId),
    Unknown(String),
}

impl ResidentWakeItemKey {
    pub(super) fn from_legacy(key: String) -> Self {
        match key.as_str() {
            "mandate" => Self::Mandate,
            "authority" => Self::Authority,
            "assignment" => Self::Assignment,
            "watch" => Self::Watch,
            "comments" => Self::Comments,
            "notices" => Self::Notices,
            "attention" => Self::Attention,
            _ => {
                if let Some(id) = key.strip_prefix("task:") {
                    Self::Task(id.to_owned())
                } else if let Some(id) = key.strip_prefix("notice:") {
                    Self::Notice(id.to_owned())
                } else if let Some(seat) = key.strip_prefix("shift_answers:") {
                    Self::ShiftAnswers(seat.to_owned())
                } else if let Some(seat) = key.strip_prefix("addressed_decisions:") {
                    Self::AddressedDecisions(seat.to_owned())
                } else if let Some(rest) = key.strip_prefix("attention:")
                    && let Some((kind, subject)) = rest.split_once(':')
                    && !kind.is_empty()
                    && !subject.is_empty()
                {
                    Self::AttentionCondition {
                        kind: kind.to_owned(),
                        subject: subject.to_owned(),
                    }
                } else {
                    Self::Unknown(key)
                }
            }
        }
    }

    pub(super) fn to_legacy(&self) -> String {
        match self {
            Self::Mandate => "mandate".into(),
            Self::Authority => "authority".into(),
            Self::Assignment => "assignment".into(),
            Self::Watch => "watch".into(),
            Self::Comments => "comments".into(),
            Self::Notices => "notices".into(),
            Self::Attention => "attention".into(),
            Self::AttentionCondition { kind, subject } => format!("attention:{kind}:{subject}"),
            Self::Notice(id) => format!("notice:{id}"),
            Self::ShiftAnswers(seat) => format!("shift_answers:{seat}"),
            Self::AddressedDecisions(seat) => format!("addressed_decisions:{seat}"),
            Self::Task(id) => format!("task:{id}"),
            Self::Unknown(key) => key.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResidentTaskWakeClass {
    Active,
    Blocked,
    Review,
    Someday,
    Done,
    Archived,
    Rejected,
    Unknown(String),
}

impl ResidentTaskWakeClass {
    fn from_legacy(class: &str) -> Self {
        match class {
            "active" => Self::Active,
            "blocked" => Self::Blocked,
            "review" => Self::Review,
            "someday" => Self::Someday,
            "done" => Self::Done,
            "archived" => Self::Archived,
            "rejected" => Self::Rejected,
            _ => Self::Unknown(class.into()),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        matches!(self, Self::Done | Self::Archived | Self::Rejected)
    }

    fn as_legacy(&self) -> &str {
        match self {
            Self::Active => "active",
            Self::Blocked => "blocked",
            Self::Review => "review",
            Self::Someday => "someday",
            Self::Done => "done",
            Self::Archived => "archived",
            Self::Rejected => "rejected",
            Self::Unknown(class) => class,
        }
    }
}

impl From<TaskStatus> for ResidentTaskWakeClass {
    fn from(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Proposed | TaskStatus::Backlog | TaskStatus::InProgress => Self::Active,
            TaskStatus::Blocked => Self::Blocked,
            TaskStatus::Review => Self::Review,
            TaskStatus::Someday => Self::Someday,
            TaskStatus::Done => Self::Done,
            TaskStatus::Archived => Self::Archived,
            TaskStatus::Rejected => Self::Rejected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResidentTaskWakeItem {
    class: ResidentTaskWakeClass,
    // The scheduler compares suffix bytes exactly. Historical suffixes can
    // contain arbitrary text, including repeated or trailing spaces.
    suffix: String,
}

impl ResidentTaskWakeItem {
    pub(super) fn new(
        status: TaskStatus,
        pr_status: Option<&str>,
        updated_at: Option<DateTime<Utc>>,
        requests: &[DecisionRequest],
    ) -> Self {
        let mut suffix = String::new();
        if let Some(pr_status) = pr_status.filter(|pr| !pr.is_empty()) {
            suffix.push_str(&format!(" pr:{pr_status}"));
        }
        if let Some(updated_at) = updated_at {
            suffix.push_str(&format!(" at:{}", updated_at.to_rfc3339()));
        }
        let settled = settled_decisions(requests);
        if !settled.is_empty() {
            suffix.push(' ');
            suffix.push_str(&settled);
        }
        Self {
            class: status.into(),
            suffix,
        }
    }

    fn from_legacy(value: String) -> Self {
        let (class, suffix) = value.split_at(value.find(' ').unwrap_or(value.len()));
        Self {
            class: ResidentTaskWakeClass::from_legacy(class),
            suffix: suffix.into(),
        }
    }

    pub(super) fn to_legacy(&self) -> String {
        format!("{}{}", self.class.as_legacy(), self.suffix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResidentWakeItem {
    Task(ResidentTaskWakeItem),
    Opaque(String),
}

/// Full held-condition snapshot, stored separately from the capped grant.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ConditionBaseline {
    pub(super) cycle: String,
    pub(super) items: BTreeMap<String, String>,
}

/// What a cycle reacts to, including the retained baseline of earlier cycles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ResidentWakeObservation(
    BTreeMap<ResidentWakeItemKey, ResidentWakeItem>,
    Option<BTreeMap<String, String>>,
);

impl ResidentWakeObservation {
    pub(super) fn from_legacy(items: ResidentWakeItems) -> Self {
        Self(
            items
                .into_iter()
                .map(|(key, value)| {
                    let key = ResidentWakeItemKey::from_legacy(key);
                    let item = if matches!(key, ResidentWakeItemKey::Task(_)) {
                        ResidentWakeItem::Task(ResidentTaskWakeItem::from_legacy(value))
                    } else {
                        ResidentWakeItem::Opaque(value)
                    };
                    (key, item)
                })
                .collect(),
            None,
        )
    }

    pub(super) fn to_legacy(&self) -> ResidentWakeItems {
        self.0
            .iter()
            .map(|(key, item)| {
                let value = match item {
                    ResidentWakeItem::Task(task) => task.to_legacy(),
                    ResidentWakeItem::Opaque(value) => value.clone(),
                };
                (key.to_legacy(), value)
            })
            .collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn tasks(&self) -> impl Iterator<Item = (&str, &ResidentTaskWakeClass)> {
        self.0.iter().filter_map(|(key, item)| match (key, item) {
            (ResidentWakeItemKey::Task(id), ResidentWakeItem::Task(task)) => {
                Some((id.as_str(), &task.class))
            }
            _ => None,
        })
    }

    /// Existing item changes always count. Tasks joining or leaving the set
    /// of subjects count only when a new one is blocked or in review. Held
    /// attention conditions count when they appear or their fingerprint
    /// changes, not when they clear. The sweep's attention digest is not an
    /// item: see [`Self::attention`].
    pub(super) fn changed_since(&self, baseline: &Self) -> bool {
        let wake_key = |key: &&ResidentWakeItemKey| **key != ResidentWakeItemKey::Attention;
        self.0
            .iter()
            .filter(|(key, _)| wake_key(key))
            .any(|(key, item)| match (key, item) {
                (
                    ResidentWakeItemKey::AttentionCondition { .. },
                    ResidentWakeItem::Opaque(fingerprint),
                ) => baseline.condition_fingerprint(key) != Some(fingerprint.as_str()),
                _ => match baseline.0.get(key) {
                    Some(before) => before != item,
                    None => match item {
                        ResidentWakeItem::Task(task) => matches!(
                            task.class,
                            ResidentTaskWakeClass::Blocked | ResidentTaskWakeClass::Review
                        ),
                        ResidentWakeItem::Opaque(_) => true,
                    },
                },
            })
            || baseline.0.keys().filter(wake_key).any(|key| {
                !matches!(
                    key,
                    ResidentWakeItemKey::Task(_) | ResidentWakeItemKey::AttentionCondition { .. }
                ) && !self.0.contains_key(key)
            })
    }

    /// Whether `other` carries no change from `self` that should keep an
    /// unchanged heartbeat from skipping: all non-condition wake items match
    /// exactly, and every condition item present in `other` matches `self`
    /// (a cleared condition does not force a model cycle). Leaves out the
    /// sweep's attention digest.
    pub(super) fn same_items_as(&self, other: &Self) -> bool {
        let non_condition = |observation: &Self| {
            observation
                .0
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key,
                        ResidentWakeItemKey::Attention
                            | ResidentWakeItemKey::AttentionCondition { .. }
                    )
                })
                .map(|(key, item)| (key.clone(), item.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        if non_condition(self) != non_condition(other) {
            return false;
        }
        other
            .0
            .iter()
            .filter(|(key, _)| matches!(key, ResidentWakeItemKey::AttentionCondition { .. }))
            .all(|(key, item)| match item {
                ResidentWakeItem::Opaque(fingerprint) => {
                    self.condition_fingerprint(key) == Some(fingerprint)
                }
                _ => self.0.get(key) == Some(item),
            })
    }

    /// The recorded fingerprint of one condition wake item, when present.
    pub(super) fn condition_fingerprint(&self, key: &ResidentWakeItemKey) -> Option<&str> {
        if let Some(items) = &self.1 {
            return items.get(&key.to_legacy()).map(String::as_str);
        }
        match self.0.get(key)? {
            ResidentWakeItem::Opaque(fingerprint) => Some(fingerprint.as_str()),
            ResidentWakeItem::Task(_) => None,
        }
    }

    pub(super) fn condition_baseline(&self) -> Option<&BTreeMap<String, String>> {
        self.1.as_ref()
    }

    /// Every held condition this baseline recorded, as `(legacy key,
    /// fingerprint)`: the full snapshot when one was stored, else the
    /// condition items of the capped grant.
    pub(super) fn condition_entries(&self) -> BTreeMap<String, String> {
        if let Some(items) = &self.1 {
            return items.clone();
        }
        self.0
            .iter()
            .filter_map(|(key, item)| match (key, item) {
                (
                    ResidentWakeItemKey::AttentionCondition { .. },
                    ResidentWakeItem::Opaque(fingerprint),
                ) => Some((key.to_legacy(), fingerprint.clone())),
                _ => None,
            })
            .collect()
    }

    /// The digest of the qualifying attention the last sweep read saw, when
    /// one was recorded.
    pub(super) fn attention(&self) -> Option<&str> {
        match self.0.get(&ResidentWakeItemKey::Attention)? {
            ResidentWakeItem::Opaque(digest) => Some(digest),
            ResidentWakeItem::Task(_) => None,
        }
    }

    pub(super) fn set_condition_baseline(&mut self, items: BTreeMap<String, String>) {
        self.1 = Some(items);
    }

    /// Record the attention digest a sweep read saw, as the next sweep's baseline.
    pub(super) fn set_attention(&mut self, digest: String) {
        self.insert(ResidentWakeItemKey::Attention, digest);
    }

    pub(super) fn insert(&mut self, key: ResidentWakeItemKey, value: String) {
        self.0.insert(key, ResidentWakeItem::Opaque(value));
    }

    pub(super) fn insert_task(&mut self, id: OrbitId, task: ResidentTaskWakeItem) {
        self.0
            .insert(ResidentWakeItemKey::Task(id), ResidentWakeItem::Task(task));
    }

    pub(super) fn overlay(&mut self, settled: Self) {
        self.0.extend(settled.0);
    }
}

/// Open decisions are already visible in the brief. Only a settlement wakes.
pub(super) fn settled_decisions(requests: &[DecisionRequest]) -> String {
    let mut settled: Vec<String> = requests
        .iter()
        .filter(|request| request.state != DecisionRequestState::Open)
        .map(|request| format!("{}={}", request.id, request.state.as_str()))
        .collect();
    settled.sort();
    if settled.is_empty() {
        String::new()
    } else {
        format!("decisions:{}", settled.join(","))
    }
}
