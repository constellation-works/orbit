/// Pathname sockets have to fit in `sockaddr_un.sun_path` (108 bytes,
/// including the trailing NUL). The longest path these fixtures bind is
/// `{dir}/workspace/.git/objects/maintenance.lock`. A managed run's `TMPDIR`
/// is already longer than that, so the directory moves to a short parent
/// when the process temp dir cannot hold it. `/dev/shm` is that parent.
/// This is the socket path only: CLI fixtures stay on the nested temp dir,
/// and nothing here falls back to `/tmp`.
fn short_socket_dir() -> tempfile::TempDir {
    const RELATIVE: &str = "workspace/.git/objects/maintenance.lock";
    const MAX_LEN: usize = 107;
    let parents = [std::env::temp_dir(), std::path::PathBuf::from("/dev/shm")];
    for parent in parents {
        let Ok(canonical) = std::fs::canonicalize(&parent) else {
            continue;
        };
        // "ogs" plus the random suffix tempfile appends, with separators.
        let estimate = canonical.as_os_str().len() + 1 + 24 + 1 + RELATIVE.len();
        if estimate >= MAX_LEN {
            continue;
        }
        let Ok(temp) = tempfile::Builder::new()
            .prefix("ogs")
            .rand_bytes(4)
            .tempdir_in(&parent)
        else {
            continue;
        };
        let longest = temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| temp.path().to_path_buf())
            .join(RELATIVE);
        if longest.as_os_str().len() < MAX_LEN {
            return temp;
        }
    }
    panic!("no directory short enough for a Git-sandbox Unix socket path");
}

#[test]
fn metadata_aliases_and_invalid_pointers_fail_closed() {
    use std::fs;

    use crate::git_sandbox::append_git_denies;
    use orbit_types::policy::ResolvedFsProfile;

    for case in [
        "symlink-entry",
        "hardlink-entry",
        "hardlink-pointer",
        "invalid-pointer",
        "special-entry",
        "special-pointer",
        "invalid-common-pointer",
    ] {
        let temp = short_socket_dir();
        let workspace = temp.path().join("workspace");
        let git_dir = workspace.join(".git");
        fs::create_dir_all(&workspace).unwrap();
        let outside = temp.path().join("outside");
        fs::write(&outside, "host state").unwrap();
        match case {
            "symlink-entry" => {
                fs::create_dir(&git_dir).unwrap();
                std::os::unix::fs::symlink(&outside, git_dir.join("HEAD")).unwrap();
            }
            "hardlink-entry" => {
                fs::create_dir(&git_dir).unwrap();
                fs::hard_link(&outside, git_dir.join("HEAD")).unwrap();
            }
            "hardlink-pointer" => fs::hard_link(&outside, &git_dir).unwrap(),
            "invalid-pointer" => fs::write(&git_dir, "not a Git pointer").unwrap(),
            "special-entry" => {
                fs::create_dir(&git_dir).unwrap();
                std::os::unix::net::UnixListener::bind(git_dir.join("socket")).unwrap();
            }
            "special-pointer" => {
                std::os::unix::net::UnixListener::bind(&git_dir).unwrap();
            }
            "invalid-common-pointer" => {
                fs::create_dir(&git_dir).unwrap();
                fs::write(git_dir.join("commondir"), "\n").unwrap();
            }
            _ => unreachable!(),
        }
        let mut profile = ResolvedFsProfile {
            name: "test".to_string(),
            read: Vec::new(),
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        };
        assert!(
            append_git_denies(&workspace, &mut profile).is_err(),
            "{case}"
        );
        assert_eq!(fs::read_to_string(outside).unwrap(), "host state");
    }
}

/// Force replacements after an entry has vanished or a directory has been
/// inspected. A retry must validate replacement leaves and retain directory
/// identities, including the root's ancestors.
#[test]
fn git_scan_revalidation_denies_unsafe_replacements() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::git_sandbox::{GitScanHookGuard, GitScanStage, append_git_denies};

    for case in [
        "symlink-leaf",
        "hardlink-leaf",
        "special-leaf",
        "symlink-directory",
        "replaced-directory",
        "replaced-directory-on-retry",
        "replaced-root",
        "replaced-ancestor",
        "missing-root",
    ] {
        let temp = short_socket_dir();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let git_dir = workspace.join(".git");
        let objects = git_dir.join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        let lock = objects.join("maintenance.lock");
        std::fs::write(&lock, "lock").unwrap();
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        let host_file = outside.join("host-file");
        std::fs::write(&host_file, "host state").unwrap();
        let vanished = Rc::new(Cell::new(false));
        let replaced = Rc::new(Cell::new(false));
        let observed = Rc::clone(&replaced);
        let scan_workspace = workspace.clone();
        let scan_host_file = host_file.clone();
        let _hook = GitScanHookGuard::install(move |stage, path| {
            if case.ends_with("leaf") || case == "replaced-directory-on-retry" {
                if stage == GitScanStage::InspectEntry && path == lock && !vanished.get() {
                    std::fs::remove_file(path)?;
                    vanished.set(true);
                } else if stage == GitScanStage::ReadDirectory && path == objects && vanished.get()
                {
                    match case {
                        "symlink-leaf" => std::os::unix::fs::symlink(&scan_host_file, &lock)?,
                        "hardlink-leaf" => std::fs::hard_link(&scan_host_file, &lock)?,
                        "special-leaf" => {
                            std::os::unix::net::UnixListener::bind(&lock)?;
                        }
                        "replaced-directory-on-retry" => {
                            std::fs::rename(&objects, root.join("original"))?;
                            std::fs::create_dir(&objects)?;
                        }
                        _ => unreachable!(),
                    }
                    observed.set(true);
                }
            } else if stage == GitScanStage::ReadDirectory && path == objects && !observed.get() {
                // The parent has already inspected and pinned this directory.
                let target = match case {
                    "replaced-root" | "missing-root" => &git_dir,
                    "replaced-ancestor" => &scan_workspace,
                    _ => &objects,
                };
                std::fs::rename(target, root.join("original"))?;
                match case {
                    "symlink-directory" => std::os::unix::fs::symlink(&outside, target)?,
                    "missing-root" => {}
                    _ => {
                        std::fs::create_dir_all(&objects)?;
                    }
                }
                observed.set(true);
            }
            Ok(())
        });
        let mut profile = orbit_types::policy::ResolvedFsProfile {
            name: "test".to_string(),
            read: Vec::new(),
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        };
        let error = append_git_denies(&workspace, &mut profile).unwrap_err();
        assert!(
            matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
            "{case}: {error}"
        );
        assert!(replaced.get(), "{case} must exercise the replacement seam");
        assert_eq!(std::fs::read_to_string(host_file).unwrap(), "host state");
    }
}

/// The OS can refuse a scan worker (thread limit). The scan must then do the
/// same checks on the calling thread: a clean store still passes, and invalid
/// metadata still returns the typed refusal the unrefused scan returns.
#[test]
fn git_scan_survives_worker_spawn_failure_with_the_same_refusals() {
    use std::fs;

    use crate::git_sandbox::{GitWorkerSpawnRefusal, append_git_denies};
    use orbit_types::policy::ResolvedFsProfile;

    let temp = short_socket_dir();
    let workspace = temp.path().join("workspace");
    let objects = workspace.join(".git/objects");
    for fan_out in ["61", "62", "63"] {
        fs::create_dir_all(objects.join(fan_out)).unwrap();
        fs::write(objects.join(fan_out).join("object"), "loose object").unwrap();
    }
    let scan = || {
        let mut profile = ResolvedFsProfile {
            name: "test".to_string(),
            read: Vec::new(),
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        };
        append_git_denies(&workspace, &mut profile)
    };
    let refusal = GitWorkerSpawnRefusal::install();
    scan().expect("a clean store passes when no worker can start");
    assert!(refusal.refused() > 0, "the spawn failure must be exercised");

    let outside = temp.path().join("outside-object");
    fs::write(&outside, "host state").unwrap();
    fs::hard_link(&outside, objects.join("62/escaped")).unwrap();
    let refused = scan().expect_err("an aliased object stays refused");
    assert!(
        matches!(refused, orbit_common::OrbitError::GitObjectLinkEscape(_)),
        "{refused}"
    );
    let text = refused.to_string();
    assert!(
        text.contains("`git clone`")
            && text.contains("`cp -l`")
            && text.contains("`--no-hardlinks`")
            && text.contains("delete the clone"),
        "hard-linked object refusal names the local-clone cause and remedy: {text}"
    );
    assert!(
        !text.contains('\n'),
        "hard-linked object refusal stays one line: {text}"
    );
    drop(refusal);
    let threaded = scan().expect_err("the unrefused scan agrees");
    assert_eq!(refused.to_string(), threaded.to_string());
    assert_eq!(fs::read_to_string(outside).unwrap(), "host state");
}

#[test]
fn symlinked_metadata_pointer_targets_fail_closed() {
    use std::fs;

    use crate::git_sandbox::append_git_denies;
    use orbit_common::OrbitError;
    use orbit_types::policy::ResolvedFsProfile;

    let empty_profile = || ResolvedFsProfile {
        name: "test".to_string(),
        read: Vec::new(),
        modify: Vec::new(),
        skip_rustdoc_env_pages: false,
    };

    for (case, target) in [
        ("gitdir-rel-slash", "sym-git/"),
        ("gitdir-rel-dot", "sym-git/."),
        ("gitdir-rel-dot-slash", "sym-git/./"),
        ("gitdir-rel-parent", "sym-mid/../real-git"),
        ("gitdir-rel-dot-parent", "sym-mid/./../real-git"),
        ("gitdir-abs-slash", "{abs}/sym-git/"),
        ("gitdir-abs-dot", "{abs}/sym-git/."),
        ("gitdir-abs-parent", "{abs}/sym-mid/../real-git"),
    ] {
        let temp = short_socket_dir();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let real_git = root.join("real-git");
        let real_mid = root.join("real-mid");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&real_git).unwrap();
        fs::create_dir_all(&real_mid).unwrap();
        std::os::unix::fs::symlink(&real_git, workspace.join("sym-git")).unwrap();
        std::os::unix::fs::symlink(&real_mid, workspace.join("sym-mid")).unwrap();
        let resolved_target = target.replace("{abs}", &workspace.display().to_string());
        fs::write(
            workspace.join(".git"),
            format!("gitdir: {resolved_target}\n"),
        )
        .unwrap();

        let mut profile = empty_profile();
        let error = append_git_denies(&workspace, &mut profile).expect_err(case);
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains("symlink"),
            "{case}: {error}"
        );
    }

    for (case, target) in [
        ("commondir-rel-slash", "../sym-common/"),
        ("commondir-rel-dot", "../sym-common/."),
        ("commondir-rel-dot-slash", "../sym-common/./"),
        ("commondir-rel-parent", "../sym-mid/../real-common"),
        ("commondir-rel-dot-parent", "../sym-mid/./../real-common"),
        ("commondir-abs-slash", "{abs}/sym-common/"),
        ("commondir-abs-dot", "{abs}/sym-common/."),
        ("commondir-abs-parent", "{abs}/sym-mid/../real-common"),
    ] {
        let temp = short_socket_dir();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let git_dir = root.join("worktree-git");
        let real_common = root.join("real-common");
        let real_mid = root.join("real-mid");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&real_common).unwrap();
        fs::create_dir_all(&real_mid).unwrap();
        std::os::unix::fs::symlink(&real_common, root.join("sym-common")).unwrap();
        std::os::unix::fs::symlink(&real_mid, root.join("sym-mid")).unwrap();
        fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        let resolved_target = target.replace("{abs}", &root.display().to_string());
        fs::write(git_dir.join("commondir"), format!("{resolved_target}\n")).unwrap();

        let mut profile = empty_profile();
        let error = append_git_denies(&workspace, &mut profile).expect_err(case);
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains("symlink"),
            "{case}: {error}"
        );
    }

    // Non-symlink targets ending in `/` and `/.` remain accepted and protect the canonical dirs.
    for suffix in ["/", "/."] {
        let temp = short_socket_dir();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let git_dir = root.join("worktree-git");
        let common_dir = root.join("common-git");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&common_dir).unwrap();
        fs::write(
            workspace.join(".git"),
            format!("gitdir: {}{suffix}\n", git_dir.display()),
        )
        .unwrap();
        fs::write(
            git_dir.join("commondir"),
            format!("../common-git{suffix}\n"),
        )
        .unwrap();

        let mut profile = empty_profile();
        append_git_denies(&workspace, &mut profile)
            .unwrap_or_else(|error| panic!("non-symlink suffix {suffix}: {error}"));
        assert!(
            profile
                .modify
                .contains(&format!("!{}/**", git_dir.display())),
            "missing git_dir deny for suffix {suffix}: {:?}",
            profile.modify
        );
        assert!(
            profile
                .modify
                .contains(&format!("!{}/**", common_dir.display())),
            "missing common_dir deny for suffix {suffix}: {:?}",
            profile.modify
        );
    }
}

#[test]
fn git_scan_tracks_link_count_growth_between_object_names() {
    use crate::git_sandbox::{GitScanHookGuard, GitScanStage, append_git_denies};
    use std::cell::Cell;
    use std::fs;

    let root = short_socket_dir();
    let root = root.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    let objects = checkout.join(".git/objects");
    fs::create_dir_all(&objects).unwrap();
    let first = objects.join("first");
    let second = objects.join("second");
    fs::write(&first, "object").unwrap();
    fs::hard_link(&first, &second).unwrap();
    let outside = root.join("outside");
    let seen = Cell::new(false);
    let _hook = GitScanHookGuard::install(move |stage, path| {
        if stage == GitScanStage::InspectEntry
            && (path == first || path == second)
            && seen.replace(true)
        {
            fs::hard_link(path, &outside)?;
        }
        Ok(())
    });
    let mut profile = orbit_types::policy::ResolvedFsProfile {
        name: "fixture".into(),
        read: Vec::new(),
        modify: Vec::new(),
        skip_rustdoc_env_pages: false,
    };
    assert!(matches!(
        append_git_denies(&checkout, &mut profile),
        Err(orbit_common::OrbitError::PolicyDenied(_))
    ));
}
