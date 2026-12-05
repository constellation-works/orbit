use orbit_common::Env;
use orbit_common::fs::generation::{Access, GenerationGuard, Participant, ParticipantRole};
use std::fs;
use std::time::Duration;

use crate::app::inventory::{self, ProcessRequest};
use crate::app::update::observed_admission_authorities;

#[cfg(unix)]
#[test]
fn inventory_keeps_later_authority_when_earlier_root_changes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let first = temp.path().join("first");
    let later = temp.path().join(".orbit");
    let alias = temp.path().join("alias");
    fs::create_dir(&first).expect("first root");
    fs::create_dir(&later).expect("later root");
    std::os::unix::fs::symlink(&later, &alias).expect("alias");
    let env = Env::from_vars([
        ("HOME", temp.path().as_os_str()),
        ("USERPROFILE", temp.path().as_os_str()),
    ]);
    let digest = "a".repeat(64);
    let identity = crate::composition::compiled_compatibility();
    let _generation = GenerationGuard::acquire(&env, &later, &digest).expect("generation");
    let _participant = GenerationGuard::join(
        &later,
        &Participant {
            digest: &digest,
            identity: &identity,
            role: ParticipantRole::Dashboard,
            access: Access::Write,
            handover: None,
            in_activity: false,
        },
        Duration::ZERO,
        || Ok(identity.store_schema.version),
    )
    .expect("participant");
    let first_for_hook = first.clone();
    let later_for_hook = later.clone();
    crate::app::update::admission::OBSERVATION_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |root| {
            if root == later_for_hook {
                fs::remove_dir(&first_for_hook).expect("remove first root");
                fs::write(&first_for_hook, "not a directory").expect("replace first root");
            }
        }));
    });
    let (roots, errors) = observed_admission_authorities(&env, Some(&first), Some(&alias));
    crate::app::update::admission::OBSERVATION_HOOK.with(|hook| *hook.borrow_mut() = None);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(roots, [first.clone(), later.clone()]);
    let list = inventory::list(
        &env,
        ProcessRequest {
            roots: &roots,
            workspace_unresolved: None,
            all: true,
        },
    );
    assert!(!list.complete, "{list:?}");
    assert!(
        list.reasons
            .iter()
            .any(|reason| reason.contains(&first.to_string_lossy().to_string())),
        "{list:?}"
    );
    assert!(
        !list
            .reasons
            .iter()
            .any(|reason| reason.contains(&later.to_string_lossy().to_string())),
        "{list:?}"
    );
    assert!(
        list.processes.iter().any(|row| row.authority_root
            == later.canonicalize().expect("canonical later")
            && row.claimed.pid == std::process::id()),
        "{list:?}"
    );
}
