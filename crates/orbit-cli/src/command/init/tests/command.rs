//! `--host-prerequisites-only` explains itself on a host with no Linux sandbox.

use crate::command::init::command::host_prerequisites_noop_notice;

#[test]
fn host_prerequisites_noop_notice_names_the_host_os() {
    let macos = host_prerequisites_noop_notice("macos");
    assert_eq!(
        macos,
        "Linux sandbox preparation is a no-op on macos; this host has no Linux sandbox prerequisites to prepare.",
        "F-14 (ORB-44805): orbit init --host-prerequisites-only on macOS must explain the no-op"
    );
    assert!(
        !macos.contains('\n'),
        "F-14 (ORB-44805): the non-Linux notice is one line"
    );
    assert_eq!(
        host_prerequisites_noop_notice("windows"),
        "Linux sandbox preparation is a no-op on windows; this host has no Linux sandbox prerequisites to prepare.",
        "F-14 (ORB-44805): the notice names the host OS it is given"
    );
}
