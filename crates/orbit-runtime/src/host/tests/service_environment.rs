use orbit_common::EnvSnapshot;
use orbit_common::process::output_capture::OUTPUT_TRUNCATED_MARKER;
use orbit_types::identity::CrewEnvVar;

use crate::host::service_environment::{LAUNCHD_TEST_REPLY, crew_source_environment_warnings};

#[test]
fn launchd_truncation_leaves_environment_unverified() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("com.orbit.web.plist"), "fixture").unwrap();
    let env = EnvSnapshot::from_vars([
        ("HOME", home.path().as_os_str()),
        ("FIXTURE_TOKEN", std::ffi::OsStr::new("shell-value")),
    ]);
    let crews = [(
        "fixture".into(),
        vec![CrewEnvVar::parse("FIXTURE_TOKEN").unwrap()],
    )];
    let reply = b"environment = {\n    OTHER_TOKEN => present\n}\n";
    let observe = |reply: Vec<u8>| {
        struct ClearReply;
        impl Drop for ClearReply {
            fn drop(&mut self) {
                LAUNCHD_TEST_REPLY.with_borrow_mut(|slot| *slot = None);
            }
        }
        LAUNCHD_TEST_REPLY.with_borrow_mut(|slot| *slot = Some(reply));
        let _clear = ClearReply;
        crew_source_environment_warnings(home.path(), &crews, &env)
    };
    let complete = observe(reply.to_vec());
    assert_eq!(complete.verified.len(), 1);
    assert!(complete.unverified.is_empty());
    let truncated = observe([reply.as_slice(), OUTPUT_TRUNCATED_MARKER].concat());
    assert!(truncated.verified.is_empty());
    assert_eq!(truncated.unverified.len(), 1);
}
