//! The one guarded write every routine definition edit runs: read the
//! file fresh, refuse a changed identity or retarget, refuse a stale
//! caller expectation, no-op when already as requested, re-parse the
//! rendered text against the expected definition, then atomically write.
//! Field-specific edits (toggle, trigger) supply only their own checks
//! and rendering, so a new edit kind cannot skip any guard.

use orbit_automation::routines::loader::ROUTINES_DIR;
use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, with_exclusive_file_lock};
use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_types::workflow::RoutineDefinition;
use std::path::{Path, PathBuf};

use super::edit_contract::{RoutineEditOutcome, RoutineEditRefusal};
use super::loader::LoadedRoutine;

#[cfg(test)]
type EditHook = Box<dyn FnMut(EditHookPoint)>;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditHookPoint {
    AfterRead,
}

#[cfg(test)]
pub(super) struct EditHookGuard;

#[cfg(test)]
impl EditHookGuard {
    pub(super) fn install(hook: impl FnMut(EditHookPoint) + 'static) -> Self {
        EDIT_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Self
    }
}

#[cfg(test)]
impl Drop for EditHookGuard {
    fn drop(&mut self) {
        EDIT_HOOK.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
thread_local! {
    static EDIT_HOOK: std::cell::RefCell<Option<EditHook>> = std::cell::RefCell::new(None);
}

/// Target path for the per-workspace advisory file lock covering every
/// routine definition edit and writing reconcile under `orbit_dir`.
///
/// [`with_exclusive_file_lock`] locks the sibling `<orbit_dir>/.routines.lock`,
/// outside `.orbit/routines/`, so the lock file is never scanned as a routine
/// definition and locking never follows a symlinked routines directory.
pub(crate) fn routines_lock_target(orbit_dir: &Path) -> PathBuf {
    orbit_dir.join(ROUTINES_DIR)
}

#[cfg(test)]
fn fire_edit_hook(point: EditHookPoint) {
    EDIT_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook(point);
        }
    });
}

/// Run the guarded write for one loaded routine.
///
/// `check_expected` refuses (by returning the caller's stale-expectation
/// refusal) when the freshly read definition no longer matches what the
/// caller observed; `already_as_requested` reports whether the fresh
/// definition already holds the requested value; `render` turns the raw
/// text and the fresh definition into the rendered text, the full
/// definition the render must parse back to, and the `Execution` message
/// naming the fields that must not change. A refusal or an already-as-
/// requested definition writes nothing.
///
/// Acquires the workspace's exclusive advisory routines lock before reading
/// and releases it after the atomic write, so overlapping edits serialize
/// instead of overwriting each other's fields.
pub(crate) fn guarded_routine_edit(
    routine: &LoadedRoutine,
    check_expected: impl FnOnce(&RoutineDefinition) -> Result<(), RoutineEditRefusal>,
    already_as_requested: impl FnOnce(&RoutineDefinition) -> bool,
    render: impl FnOnce(
        &str,
        RoutineDefinition,
    ) -> Result<(String, RoutineDefinition, &'static str), OrbitError>,
) -> Result<Result<RoutineEditOutcome, RoutineEditRefusal>, OrbitError> {
    let lock_target = routines_lock_target(&routine.source_orbit_dir);
    with_exclusive_file_lock(&lock_target, "routines", || {
        let raw = std::fs::read_to_string(&routine.path)
            .map_err(|error| OrbitError::Io(format!("read {}: {error}", routine.path.display())))?;
        #[cfg(test)]
        fire_edit_hook(EditHookPoint::AfterRead);
        let current = parse_routine_yaml(&raw)?;
        if current.name != routine.definition.name {
            return Err(OrbitError::InvalidInput(format!(
                "routine definition at {} changed identity from '{}' to '{}'",
                routine.path.display(),
                routine.definition.name,
                current.name
            )));
        }
        if current.target != routine.definition.target {
            return Ok(Err(RoutineEditRefusal::TargetMismatch {
                actual_target: current.target,
            }));
        }
        if let Err(refusal) = check_expected(&current) {
            return Ok(Err(refusal));
        }
        if already_as_requested(&current) {
            return Ok(Ok(RoutineEditOutcome { changed: false }));
        }
        let (rendered, expected, changed_fields_message) = render(&raw, current)?;
        if parse_routine_yaml(&rendered)? != expected {
            return Err(OrbitError::Execution(changed_fields_message.to_string()));
        }
        atomic_write_text(&routine.path, &rendered).map_err(|error| {
            OrbitError::Io(format!("write {}: {error}", routine.path.display()))
        })?;
        Ok(Ok(RoutineEditOutcome { changed: true }))
    })
}
