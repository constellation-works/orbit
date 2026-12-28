use orbit_common::OrbitError;
use orbit_common::text::unicode_lower;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{DecisionRequestState, TaskStatus};
use std::str::FromStr;

use super::model::GlobalSearchParams;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SearchStatusFilters {
    pub(super) task: Option<Vec<TaskStatus>>,
    pub(super) friction: Option<FrictionStatus>,
    pub(super) decision: Option<Vec<DecisionRequestState>>,
}

impl SearchStatusFilters {
    pub(super) fn parse(raw_statuses: &[String]) -> Result<Self, OrbitError> {
        // Status tokens are kind-qualified to avoid cross-corpus ambiguity.
        let mut filters = Self::default();
        for raw in raw_statuses {
            for token in raw
                .split(',')
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                let Some((kind, value)) = token.split_once(':') else {
                    return Err(status_token_error(
                        format!("status token `{token}` must use `kind:value` form"),
                        token,
                    ));
                };
                let kind = kind.trim().to_ascii_lowercase();
                let value = value.trim().to_ascii_lowercase();
                if kind.is_empty() || value.is_empty() {
                    return Err(status_token_error(
                        format!("status token `{token}` must use `kind:value` form"),
                        &value,
                    ));
                }
                match kind.as_str() {
                    "task" => filters.push_task_status(&value)?,
                    "friction" => filters.set_friction_status(&value)?,
                    "decision" => filters.push_decision_status(&value)?,
                    other => {
                        return Err(status_token_error(
                            format!(
                                "invalid status kind `{other}` in token `{token}`; expected task, friction or decision"
                            ),
                            &value,
                        ));
                    }
                }
            }
        }
        Ok(filters)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.task.is_none() && self.friction.is_none() && self.decision.is_none()
    }

    fn push_task_status(&mut self, value: &str) -> Result<(), OrbitError> {
        let statuses = self.task.get_or_insert_with(Vec::new);
        if value == "open" {
            extend_unique(statuses, task_open_statuses());
            return Ok(());
        }
        let status = TaskStatus::from_str(value).map_err(|_| {
            OrbitError::InvalidInput(format!(
                "invalid status `{value}` for kind `task`; expected open, proposed, backlog, in-progress, review, done, blocked, archived, rejected, or someday"
            ))
        })?;
        push_unique(statuses, status);
        Ok(())
    }

    fn push_decision_status(&mut self, value: &str) -> Result<(), OrbitError> {
        let state = DecisionRequestState::from_name(value).ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "invalid status `{value}` for kind `decision`; expected open, answered, superseded, or expired"
            ))
        })?;
        push_unique(self.decision.get_or_insert_with(Vec::new), state);
        Ok(())
    }

    fn set_friction_status(&mut self, value: &str) -> Result<(), OrbitError> {
        let status = FrictionStatus::from_str(value).map_err(|_| {
            OrbitError::InvalidInput(format!(
                "invalid status `{value}` for kind `friction`; expected open, triaged, or resolved"
            ))
        })?;
        self.friction = Some(status);
        Ok(())
    }
}

/// The validated `exclude_tag` filter: tags a hit must not carry.
///
/// An entry ending in `:*` names a namespace and drops every tag that starts
/// with the text before the `*`; any other entry drops only that exact tag.
/// Matching folds case with `unicode_lower`, the fold friction SQL applies to
/// stored tags, so task and friction searches drop the same tags. Entries are
/// folded before a trailing `*` is split off, so the namespace prefix folds the
/// way the tags it matches do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ExcludeTags {
    exact: Vec<String>,
    /// Lowercase prefixes, each ending in `:`.
    namespaces: Vec<String>,
}

impl ExcludeTags {
    /// Validate `excluded` against the required `tags`. An empty entry, a
    /// bare `*`, a `*` outside a trailing `<namespace>:*`, or a tag that
    /// `tags` also requires is invalid input.
    pub(super) fn parse(tags: &[String], excluded: &[String]) -> Result<Self, OrbitError> {
        let mut parsed = Self::default();
        for raw in excluded {
            let entry = unicode_lower(raw.trim());
            if let Some(namespace) = entry.strip_suffix('*') {
                if namespace.len() < 2 || !namespace.ends_with(':') || namespace.contains('*') {
                    return Err(invalid_exclude_entry(raw));
                }
                push_unique(&mut parsed.namespaces, namespace.to_string());
            } else if entry.is_empty() || entry.contains('*') {
                return Err(invalid_exclude_entry(raw));
            } else {
                push_unique(&mut parsed.exact, entry);
            }
        }
        for tag in tags {
            let tag = unicode_lower(tag.trim());
            if tag.is_empty() {
                continue;
            }
            if parsed.matches_tag(&tag) {
                return Err(OrbitError::InvalidInput(format!(
                    "tag `{tag}` is both required by `tag` and dropped by `exclude_tag`; remove it from one of them"
                )));
            }
        }
        Ok(parsed)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.namespaces.is_empty()
    }

    pub(super) fn exact(&self) -> &[String] {
        &self.exact
    }

    pub(super) fn namespaces(&self) -> &[String] {
        &self.namespaces
    }

    /// Whether `tags` holds a tag this filter drops.
    pub(super) fn excludes(&self, tags: &[String]) -> bool {
        !self.is_empty() && tags.iter().any(|tag| self.matches_tag(&unicode_lower(tag)))
    }

    fn matches_tag(&self, folded_tag: &str) -> bool {
        self.exact.iter().any(|exact| exact == folded_tag)
            || self
                .namespaces
                .iter()
                .any(|namespace| folded_tag.starts_with(namespace.as_str()))
    }
}

fn invalid_exclude_entry(raw: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "invalid `exclude_tag` entry `{raw}`; use an exact tag such as `design` or a namespace such as `auto-task:*`"
    ))
}

pub(super) fn task_has_all_tags(task: &orbit_types::task::Task, tag_filter: &[String]) -> bool {
    tag_filter.iter().all(|needle| {
        task.tags
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(needle))
    })
}

fn status_token_error(message: String, value: &str) -> OrbitError {
    let value = value.trim().to_ascii_lowercase();
    let mut suggestions = Vec::new();
    if value == "open" || TaskStatus::from_str(&value).is_ok() {
        suggestions.push(format!("task:{value}"));
    }
    if FrictionStatus::from_str(&value).is_ok() {
        suggestions.push(format!("friction:{value}"));
    }
    if DecisionRequestState::from_name(&value).is_some() {
        suggestions.push(format!("decision:{value}"));
    }
    let hint = if suggestions.is_empty() {
        "use a token such as `task:open`, `friction:open` or `decision:answered`".to_string()
    } else {
        format!(
            "did you mean {}?",
            suggestions
                .iter()
                .map(|suggestion| format!("`{suggestion}`"))
                .collect::<Vec<_>>()
                .join(" or ")
        )
    };
    OrbitError::invalid_input_with_suggestions(format!("{message}; {hint}"), suggestions)
}

fn push_unique<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn extend_unique<T: Copy + PartialEq>(values: &mut Vec<T>, incoming: &[T]) {
    for value in incoming {
        push_unique(values, *value);
    }
}

fn task_open_statuses() -> &'static [TaskStatus] {
    &[
        TaskStatus::Proposed,
        TaskStatus::Backlog,
        TaskStatus::InProgress,
        TaskStatus::Review,
        TaskStatus::Blocked,
    ]
}

pub(super) fn task_hidden_statuses() -> &'static [TaskStatus] {
    &[
        TaskStatus::Done,
        TaskStatus::Rejected,
        TaskStatus::Archived,
        TaskStatus::Someday,
    ]
}

pub(super) fn friction_hidden_statuses() -> &'static [FrictionStatus] {
    &[FrictionStatus::Triaged, FrictionStatus::Resolved]
}

pub(super) fn decision_hidden_states() -> &'static [DecisionRequestState] {
    &[
        DecisionRequestState::Open,
        DecisionRequestState::Superseded,
        DecisionRequestState::Expired,
    ]
}

/// The request states a decision query matches: the explicit `decision:`
/// tokens, else every state with `all`, else answered requests only.
pub(super) fn resolve_decision_states(
    params: &GlobalSearchParams,
    status_filters: &SearchStatusFilters,
) -> Vec<DecisionRequestState> {
    if let Some(states) = &status_filters.decision {
        return states.clone();
    }
    if params.all {
        let mut states = vec![DecisionRequestState::Answered];
        states.extend_from_slice(decision_hidden_states());
        return states;
    }
    vec![DecisionRequestState::Answered]
}

pub(super) fn resolve_task_statuses(
    params: &GlobalSearchParams,
    status_filters: &SearchStatusFilters,
) -> Vec<TaskStatus> {
    if let Some(statuses) = &status_filters.task {
        return statuses.clone();
    }
    let mut set = task_open_statuses().to_vec();
    if params.all {
        set.extend_from_slice(task_hidden_statuses());
    }
    set
}
