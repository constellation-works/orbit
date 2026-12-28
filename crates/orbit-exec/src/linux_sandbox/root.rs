//! Compose the read-only host view beneath Bubblewrap's own root.
//!
//! In a single-user namespace a bind of the host root reports an unmapped
//! owner even for `/`. Programs that check every ancestor of a private
//! directory then reject their own files under the private `/tmp`. Keep
//! the namespace mapping intact and let Bubblewrap create just the root.
//! A non-recursive remount seals it without changing any child mount.

use std::io;

/// Why no plan can be compiled where `/` is not the host's own, as inside a
/// worker's sandbox.
#[cfg(any(target_os = "linux", feature = "test-support"))]
pub(super) const HOST_ROOT_REFUSAL: &str =
    "sandbox host root must be root-owned and not writable by group or others";

pub(super) fn base_namespace_args() -> io::Result<Vec<String>> {
    base_namespace_args_with(append_host_entries)
}

fn base_namespace_args_with(
    append: impl FnOnce(&mut Vec<String>) -> io::Result<()>,
) -> io::Result<Vec<String>> {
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
    append(&mut args)?;
    // Other targets only render the plan for tests. Never enumerate their
    // root as though it were a Linux host.
    #[cfg(not(target_os = "linux"))]
    let _ = append;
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

#[cfg(all(target_os = "linux", feature = "test-support"))]
pub(super) fn golden_namespace_args() -> io::Result<Vec<String>> {
    base_namespace_args_with(|_| Ok(()))
}

#[cfg(not(target_os = "linux"))]
fn append_host_entries(_: &mut Vec<String>) -> io::Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn append_host_entries(args: &mut Vec<String>) -> io::Result<()> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    // Never substitute a trusted-looking root for a foreign or mutable
    // ancestor. Only the host administrator may replace these entries.
    let root = fs::symlink_metadata("/")?;
    validate_root(root.uid(), root.mode())?;
    let mut entries = fs::read_dir("/")?
        .map(|entry| entry.map(|item| item.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    append_entries(
        args,
        entries,
        |path| {
            let metadata = fs::symlink_metadata(path)?;
            Ok((metadata.is_symlink(), metadata.uid()))
        },
        |path| fs::read_link(path),
    )
}

#[cfg(target_os = "linux")]
fn validate_root(uid: u32, mode: u32) -> io::Result<()> {
    if uid != 0 || mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            HOST_ROOT_REFUSAL,
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn append_entries(
    args: &mut Vec<String>,
    entries: Vec<std::path::PathBuf>,
    metadata: impl Fn(&std::path::Path) -> io::Result<(bool, u32)>,
    read_link: impl Fn(&std::path::Path) -> io::Result<std::path::PathBuf>,
) -> io::Result<()> {
    for path in entries {
        let name = path.to_str().ok_or_else(invalid_path)?;
        if matches!(name, "/dev" | "/proc" | "/tmp") {
            continue;
        }
        // Preserve merged-/usr links as links. A second bind of the target
        // could provide another path around a later mask.
        let (is_symlink, uid) = metadata(&path)?;
        if is_symlink {
            if uid != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "sandbox host root symlink must be root-owned",
                ));
            }
            let target = read_link(&path)?;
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

/// Render a synthetic root through the production ownership checks for tests.
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub fn render_test_host_entries(
    uid: u32,
    mode: u32,
    entries: &[(&str, Option<(&str, u32)>)],
) -> io::Result<Vec<String>> {
    validate_root(uid, mode)?;
    let paths = entries
        .iter()
        .map(|(path, _)| std::path::PathBuf::from(path))
        .collect();
    let mut args = Vec::new();
    append_entries(
        &mut args,
        paths,
        |path| {
            let link = entries
                .iter()
                .find(|(name, _)| path == std::path::Path::new(name))
                .and_then(|(_, link)| *link);
            Ok((link.is_some(), link.map_or(0, |(_, owner)| owner)))
        },
        |path| {
            let target = entries
                .iter()
                .find(|(name, _)| path == std::path::Path::new(name))
                .and_then(|(_, link)| *link)
                .map(|(target, _)| target)
                .ok_or_else(invalid_path)?;
            Ok(std::path::PathBuf::from(target))
        },
    )?;
    Ok(args)
}
