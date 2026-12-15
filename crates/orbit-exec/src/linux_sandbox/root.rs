//! Compose the read-only host view beneath Bubblewrap's own root.
//!
//! In a single-user namespace a bind of the host root reports an unmapped
//! owner even for `/`. Programs that check every ancestor of a private
//! directory then reject their own files under the private `/tmp`. Keep
//! the namespace mapping intact and let Bubblewrap create just the root.
//! A non-recursive remount seals it without changing any child mount.

use std::io;

pub(super) fn base_namespace_args() -> io::Result<Vec<String>> {
    let mut args = Vec::from(
        [
            "--die-with-parent",
            "--new-session",
            "--unshare-all",
            "--share-net",
        ]
        .map(String::from),
    );
    #[cfg(target_os = "linux")]
    append_host_entries(&mut args)?;
    // Other targets only render the plan for tests. Never enumerate their
    // root as though it were a Linux host.
    #[cfg(not(target_os = "linux"))]
    args.extend(["--ro-bind", "/", "/"].map(String::from));

    args.extend(
        [
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--remount-ro",
            "/",
        ]
        .map(String::from),
    );
    Ok(args)
}

#[cfg(target_os = "linux")]
fn append_host_entries(args: &mut Vec<String>) -> io::Result<()> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    // Never substitute a trusted-looking root for a foreign or mutable
    // ancestor. Only the host administrator may replace these entries.
    let root = fs::symlink_metadata("/")?;
    if root.uid() != 0 || root.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "sandbox host root must be root-owned and not writable by group or others",
        ));
    }
    let mut entries = fs::read_dir("/")?
        .map(|entry| entry.map(|item| item.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        let name = path.to_str().ok_or_else(invalid_path)?;
        if matches!(name, "/dev" | "/proc" | "/tmp") {
            continue;
        }
        // Preserve merged-/usr links as links. A second bind of the target
        // could provide another path around a later mask.
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_symlink() {
            if metadata.uid() != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "sandbox host root symlink must be root-owned",
                ));
            }
            let target = fs::read_link(&path)?;
            let target = target.to_str().ok_or_else(invalid_path)?;
            args.extend(["--symlink", target, name].map(String::from));
        } else {
            args.extend(["--ro-bind", name, name].map(String::from));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "sandbox root entry is not UTF-8",
    )
}
