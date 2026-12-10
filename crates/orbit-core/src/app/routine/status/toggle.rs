use super::*;
use crate::app::routine::edit_contract::{RoutineEditOutcome, RoutineEditRefusal};
use crate::app::routine::guarded_edit::guarded_routine_edit;

/// The two operator actions on a tripped routine's circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineBreakerAction {
    /// Close the breaker now.
    Reset,
    /// Let one fire through on the next scheduler tick.
    Bypass,
}

impl RoutineBreakerAction {
    /// The stable lowercase name surfaces report: `reset` or `bypass`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Bypass => "bypass",
        }
    }
}

/// What a breaker control did on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineBreakerOutcome {
    /// The breaker was tripped and the action was recorded.
    Changed,
    /// The breaker was not tripped on this host; nothing was recorded.
    NotTripped,
}

impl RoutineBreakerOutcome {
    /// `true` when the control changed the breaker.
    pub fn changed(self) -> bool {
        self == Self::Changed
    }
}

/// Select routine `name` from `report` for a definition edit.
///
/// The one selection every edit surface runs (toggle, trigger edit and the
/// breaker controls): an owner-only definition is refused with the owner
/// named, an unlisted name is not found, and `source` (workspace name and
/// `.orbit` directory, when the report spans more than the caller's checkout)
/// must match the routine's.
pub fn select_listed_routine<'a>(
    report: &'a RoutineStatusReport,
    name: &str,
    source: Option<(&str, &Path)>,
) -> Result<&'a LoadedRoutine, RoutineEditRefusal> {
    select_listed_routine_in(
        report,
        name,
        source.map(|(workspace, dir)| (workspace, Some(dir))),
    )
}

/// [`select_listed_routine`] where the caller may know only the source
/// workspace's name: a `None` directory skips the `.orbit` directory check.
fn select_listed_routine_in<'a>(
    report: &'a RoutineStatusReport,
    name: &str,
    source: Option<(&str, Option<&Path>)>,
) -> Result<&'a LoadedRoutine, RoutineEditRefusal> {
    if let Some(owned) = report
        .owner_only
        .iter()
        .find(|owned| owned.routine.definition.name == name)
    {
        return Err(RoutineEditRefusal::OwnerAuthority {
            reason: owned.reason.clone(),
            owner_machine: owned.owner_machine.clone(),
        });
    }
    let Some(status) = report
        .statuses
        .iter()
        .find(|status| status.routine.definition.name == name)
    else {
        return Err(RoutineEditRefusal::NotFound { name: name.into() });
    };
    let routine = &status.routine;
    if source.is_some_and(|(workspace, orbit_dir)| {
        routine.source_workspace != workspace
            || orbit_dir.is_some_and(|dir| routine.source_orbit_dir != dir)
    }) {
        return Err(RoutineEditRefusal::WorkspaceMismatch {
            name: name.into(),
            source_workspace: routine.source_workspace.clone(),
        });
    }
    Ok(routine)
}

/// [`select_listed_routine`] plus the caller's `target` check: the one
/// selection every `*_listed_*` edit runs before its guarded write.
pub(crate) fn select_listed_routine_for_target<'a>(
    report: &'a RoutineStatusReport,
    name: &str,
    source: Option<(&str, &Path)>,
    target: &str,
) -> Result<&'a LoadedRoutine, RoutineEditRefusal> {
    let routine = select_listed_routine(report, name, source)?;
    if routine.definition.target.as_ref_string() != target {
        return Err(RoutineEditRefusal::TargetMismatch {
            actual_target: routine.definition.target.clone(),
        });
    }
    Ok(routine)
}

/// Select routine `name` from `report` and toggle its versioned `enabled`.
///
/// Selection is [`select_listed_routine`]; the caller's `target` must still
/// be the definition's before [`set_routine_enabled`] writes. Every refusal,
/// including a stale expectation or a retargeted definition, is one
/// [`RoutineEditRefusal`]. The outer error is a failed write.
pub fn toggle_listed_routine(
    report: &RoutineStatusReport,
    name: &str,
    source: Option<(&str, &Path)>,
    target: &str,
    expected_enabled: bool,
    enabled: bool,
) -> Result<Result<RoutineEditOutcome, RoutineEditRefusal>, OrbitError> {
    let routine = match select_listed_routine_for_target(report, name, source, target) {
        Ok(routine) => routine,
        Err(refusal) => return Ok(Err(refusal)),
    };
    set_routine_enabled(routine, expected_enabled, enabled)
}

/// The routine's next scheduled occurrence, rendered host-local.
///
/// This is the schedule coming around again, not the sweep's catch-up
/// eligibility: a routine holding a missed slot under `catch_up_once` is due
/// for that earlier slot while this still points forward. The projection comes
/// from the shared cron owner so routine status and auto-task status pin slots
/// to the minute identically. An unparseable cron projects nothing; the display
/// state reports why.
pub(crate) fn next_scheduled_occurrence(cron: &str, now: &DateTime<Local>) -> Option<String> {
    parse_cron(cron)
        .and_then(|cron| next_occurrence(&cron, now))
        .ok()
        .map(|slot| slot.to_rfc3339())
}

/// Change only the typed `enabled` field of a routine definition.
///
/// The path comes from a freshly loaded [`LoadedRoutine`], never from a
/// transport payload. That routine is also the caller's selection: a file
/// retargeted since it was loaded is refused before its `enabled` state is
/// considered. The surgical edit preserves comments and field ordering;
/// the rewritten document is parsed and compared before the atomic rename so a
/// toggle cannot accidentally alter any other routine behavior.
pub fn set_routine_enabled(
    routine: &LoadedRoutine,
    expected_enabled: bool,
    enabled: bool,
) -> Result<Result<RoutineEditOutcome, RoutineEditRefusal>, OrbitError> {
    guarded_routine_edit(
        routine,
        |current| {
            if current.enabled != expected_enabled {
                Err(RoutineEditRefusal::StaleState {
                    actual_enabled: current.enabled,
                })
            } else {
                Ok(())
            }
        },
        |current| current.enabled == enabled,
        |raw, mut expected| {
            let rendered = rewrite_enabled_line(raw, enabled)?;
            expected.enabled = enabled;
            Ok((
                rendered,
                expected,
                "routine toggle validation changed fields other than enabled",
            ))
        },
    )
}

/// Rewrite only the top-level `enabled:` line of a routine document, keeping
/// every other byte — comments, ordering, trailing comment on that line —
/// intact. Managed-routine refresh uses it too, so a shipped-template change
/// never silently flips an operator's opt-in back to the template default.
pub(crate) fn rewrite_enabled_line(raw: &str, enabled: bool) -> Result<String, OrbitError> {
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let has_enabled = raw
        .lines()
        .any(|line| line.trim_end_matches('\r').starts_with("enabled:"));
    let mut rendered = String::with_capacity(raw.len() + 16);
    let mut replaced = false;
    for line in raw.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        let ending = &line[content.len()..];
        if !replaced && content.starts_with("enabled:") {
            let suffix = content
                .split_once('#')
                .map(|(_, comment)| format!(" # {}", comment.trim()))
                .unwrap_or_default();
            rendered.push_str(&format!("enabled: {enabled}{suffix}{ending}"));
            replaced = true;
        } else {
            rendered.push_str(line);
            if !has_enabled && !replaced && content.starts_with("name:") {
                if ending.is_empty() {
                    rendered.push_str(newline);
                }
                rendered.push_str(&format!("enabled: {enabled}{newline}"));
                replaced = true;
            }
        }
    }
    if !replaced {
        return Err(OrbitError::InvalidInput(
            "routine definition has no canonical top-level `name:` or `enabled:` field".to_string(),
        ));
    }
    Ok(rendered)
}

/// Pause a routine on this host (host-local, never synced). Returns `false`
/// when it was already paused.
pub fn pause_routine(
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
    actor: &str,
) -> Result<bool, OrbitError> {
    let store = crate::app::routine::store::open_routine_store(opener, global_root)?;
    store.write(|tx| tx.routine().insert_pause(name, actor))
}

/// Clear a host-local pause. Returns `false` when it was not paused.
pub fn resume_routine(
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
) -> Result<bool, OrbitError> {
    let store = crate::app::routine::store::open_routine_store(opener, global_root)?;
    store.write(|tx| tx.routine().delete_pause(name))
}

/// Close a routine's open circuit breaker now, recording the reset under
/// `actor`. Returns `false` when it was not open.
fn reset_routine_breaker(
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
    actor: &str,
) -> Result<bool, OrbitError> {
    let store = crate::app::routine::store::open_routine_store(opener, global_root)?;
    orbit_automation::routines::breaker::reset_breaker(&store, name, actor)
}

/// Let one fire of a routine through its open circuit breaker on the next
/// sweep, recording the bypass under `actor`. Returns `false` when it was not
/// open.
fn bypass_routine_breaker(
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
    actor: &str,
) -> Result<bool, OrbitError> {
    let store = crate::app::routine::store::open_routine_store(opener, global_root)?;
    orbit_automation::routines::breaker::request_breaker_bypass(&store, name, actor)
}

/// Select routine `name` from `report` and reset or bypass its circuit
/// breaker, recording the action under `actor`.
///
/// Selection is the one every routine edit runs (`select_listed_routine`):
/// an owner-only routine is refused with the owner named and an unlisted name
/// is not found. `source` is the caller's workspace name, and the `.orbit`
/// directory when it knows one; a routine of another source is refused. Every
/// refusal is one [`RoutineEditRefusal`]; the outer error is a failed store
/// write.
pub fn control_listed_routine_breaker(
    opener: StoreOpener,
    global_root: &Path,
    report: &RoutineStatusReport,
    name: &str,
    source: Option<(&str, Option<&Path>)>,
    action: RoutineBreakerAction,
    actor: &str,
) -> Result<Result<RoutineBreakerOutcome, RoutineEditRefusal>, OrbitError> {
    if let Err(refusal) = select_listed_routine_in(report, name, source) {
        return Ok(Err(refusal));
    }
    let changed = match action {
        RoutineBreakerAction::Reset => reset_routine_breaker(opener, global_root, name, actor)?,
        RoutineBreakerAction::Bypass => bypass_routine_breaker(opener, global_root, name, actor)?,
    };
    Ok(Ok(if changed {
        RoutineBreakerOutcome::Changed
    } else {
        RoutineBreakerOutcome::NotTripped
    }))
}

/// Newest circuit-breaker events of one routine on this host, newest first
/// (for `routine show`). Read-only, like [`super::recent_fires`].
pub fn routine_breaker_events(
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
    limit: usize,
) -> Result<Vec<orbit_store::contract::RoutineBreakerEvent>, OrbitError> {
    let store = crate::app::routine::store::open_existing_routine_store(opener, global_root)?;
    store.read()?.routine().breaker_events(name, limit)
}
