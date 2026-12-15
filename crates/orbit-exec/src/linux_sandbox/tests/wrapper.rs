//! Security invariant: only the host path and a root-owned bundled binary are
//! ever executed as the Bubblewrap wrapper. A copy any unprivileged principal
//! could have written — the sandboxed agent included — is refused before
//! spawn, which the spawn boundary cannot demonstrate without a root-owned
//! fixture.

use crate::linux_sandbox::wrapper::{
    HOST_BWRAP_PATH, WrapperEntry, ownership_refusal, verified_bwrap_path_at,
};

#[test]
fn only_root_owned_unwritable_non_setuid_entries_qualify() {
    use WrapperEntry::{Directory, File};
    for (expected, kind_matches, uid, mode, refusal) in [
        (File, true, 0, 0o755, None),
        (File, true, 0, 0o555, None),
        (File, false, 0, 0o755, Some("is not a regular file")),
        (File, true, 1000, 0o755, Some("is not owned by root")),
        (File, true, 0, 0o775, Some("is writable by group or others")),
        (File, true, 0, 0o757, Some("is writable by group or others")),
        (File, true, 0, 0o4755, Some("is setuid or setgid")),
        (File, true, 0, 0o2755, Some("is setuid or setgid")),
        (File, true, 0, 0o644, Some("is not executable")),
        (Directory, true, 0, 0o755, None),
        (Directory, false, 0, 0o755, Some("is not a real directory")),
        (Directory, true, 1000, 0o700, Some("is not owned by root")),
        (
            Directory,
            true,
            0,
            0o1777,
            Some("is writable by group or others"),
        ),
        (
            Directory,
            true,
            0,
            0o775,
            Some("is writable by group or others"),
        ),
    ] {
        assert_eq!(
            ownership_refusal(expected, kind_matches, uid, mode),
            refusal,
            "{expected:?} kind_matches={kind_matches} uid={uid} mode={mode:o}"
        );
    }
}

#[cfg(target_os = "linux")]
/// Unit admission: security invariant through verified_bwrap_path_at with an injected
/// bundled path. The public spawn only verifies the two fixed host paths;
/// reproducing this ownership/symlink failure there requires privileged writes.
#[test]
fn a_user_writable_or_symlinked_bundled_copy_is_refused_before_spawn() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");

    // A byte-identical copy of a root-owned binary is still refused: what
    // makes the wrapper trustworthy is that no unprivileged process can
    // replace it, not its contents at the time of the check.
    let copy = root.join("bwrap");
    std::fs::copy("/usr/bin/true", &copy).expect("copy a system binary");
    let copy_display = copy.display().to_string();

    // SAFETY: `geteuid` only reads the current process's effective uid.
    if unsafe { libc::geteuid() } != 0 {
        let error = verified_bwrap_path_at(&copy_display, &copy)
            .expect_err("a user-owned bundled copy must be refused")
            .to_string();
        assert!(
            error.contains(&format!("{copy_display} is not owned by root")),
            "{error}"
        );
    } else {
        // Under root a copied binary is root-owned; transfer ownership to a
        // non-root UID to exercise the ownership check on the binary itself,
        // and independently verify a root-owned group-writable copy so refusal
        // is deterministic even in a single-UID user namespace where `chown`
        // cannot map a non-root UID (and never depends on `/tmp` permissions).
        let chowned = std::os::unix::fs::chown(&copy, Some(65534), None)
            .or_else(|_| std::os::unix::fs::chown(&copy, Some(1), None))
            .is_ok();
        if chowned {
            let error = verified_bwrap_path_at(&copy_display, &copy)
                .expect_err("a non-root-owned bundled copy must be refused")
                .to_string();
            assert!(
                error.contains(&format!("{copy_display} is not owned by root")),
                "{error}"
            );
        }

        let writable_copy = root.join("bwrap-writable");
        std::fs::copy("/usr/bin/true", &writable_copy).expect("copy writable system binary");
        std::fs::set_permissions(&writable_copy, std::fs::Permissions::from_mode(0o775))
            .expect("make root-owned copy group-writable");
        let writable_display = writable_copy.display().to_string();
        let error = verified_bwrap_path_at(&writable_display, &writable_copy)
            .expect_err("a group-writable root-owned bundled copy must be refused")
            .to_string();
        assert!(
            error.contains(&format!(
                "{writable_display} is writable by group or others"
            )),
            "{error}"
        );
    }

    let link_dir = root.join("link");
    std::fs::create_dir(&link_dir).expect("link directory");
    let link = link_dir.join("bwrap");
    std::os::unix::fs::symlink("/usr/bin/true", &link).expect("symlink");
    let link_display = link.display().to_string();
    let error = verified_bwrap_path_at(&link_display, &link)
        .expect_err("a symlinked bundled path must be refused")
        .to_string();
    assert!(
        error.contains(&format!("{link_display} is not a regular file")),
        "{error}"
    );
}

#[test]
fn only_the_two_fixed_paths_are_trusted_wrappers() {
    let bundled = std::path::Path::new("/usr/local/libexec/orbit/bwrap");
    assert_eq!(
        verified_bwrap_path_at(HOST_BWRAP_PATH, bundled).expect("host path"),
        std::path::Path::new(HOST_BWRAP_PATH)
    );
    for other in [
        "/usr/local/bin/bwrap",
        "bwrap",
        "/tmp/bwrap",
        "/usr/bin/../bin/bwrap",
        "/usr/local/libexec/orbit/../orbit/bwrap",
    ] {
        let error = verified_bwrap_path_at(other, bundled)
            .expect_err("any other wrapper path must be refused")
            .to_string();
        assert!(
            error.contains("refusing untrusted Bubblewrap wrapper"),
            "{error}"
        );
    }
}
