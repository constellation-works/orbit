//! Directories and files hidden from a Bubblewrap child behind a read-only
//! stand-in.
//!
//! A mask is a `--ro-bind <sentinel> <target>` for a directory, or a
//! `--dev-bind /dev/null <file>` for a single file, emitted after every other
//! mount of the plan, so no earlier policy grant or alias bind can expose the
//! target again. A mount works on one path, so a target the child could also
//! reach through a second path would stay readable there. The plan is refused
//! instead of started with an incomplete mask: both the plan's own alias binds
//! and every mount the read-only host view carries are checked, along with
//! what is mounted beneath a masked directory.

use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use super::rules::canonical_existing;
use super::types::LinuxBwrapMask;

/// Mountinfo of the process compiling the plan: the host view that the
/// recursive read-only binds hand to the child.
const MOUNTINFO: &str = "/proc/self/mountinfo";

/// One `/proc/self/mountinfo` line, reduced to what an alias check needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MountEntry {
    /// `major:minor` of the filesystem, as mountinfo prints it.
    pub(super) device: String,
    /// The directory inside that filesystem the mount shows.
    pub(super) root: PathBuf,
    /// Where it is mounted.
    pub(super) mount_point: PathBuf,
}

/// What the child would see at `path`: the directory `inside` a filesystem,
/// put there by the mount at index `mount`.
struct MountedView<'a> {
    mount: usize,
    device: &'a str,
    inside: &'a Path,
    path: &'a Path,
}

/// Parse the host mount table of the process compiling the plan. `purpose`
/// names the check in the error raised when the table cannot be read.
pub(super) fn read_host_mountinfo(purpose: &str) -> Result<Vec<MountEntry>, OrbitError> {
    let text = std::fs::read_to_string(MOUNTINFO).map_err(|error| {
        OrbitError::Execution(format!(
            "read {MOUNTINFO} to check {purpose} for aliases: {error}"
        ))
    })?;
    Ok(parse_mountinfo(&text))
}

pub(super) fn append_mask_mounts(
    out: &mut Vec<String>,
    mask: &LinuxBwrapMask,
) -> Result<(), OrbitError> {
    let sentinel = canonical_existing(&mask.sentinel, "sandbox mask sentinel")?;
    if !sentinel.is_dir() {
        return Err(OrbitError::PolicyDenied(format!(
            "sandbox mask sentinel `{}` is not a directory",
            sentinel.display()
        )));
    }
    let mounts = read_host_mountinfo("masked directories")?;
    let mut masked_dirs = Vec::new();
    for target in &mask.targets {
        let target = canonical_existing(target, "masked directory")?;
        if !target.is_dir() {
            return Err(OrbitError::PolicyDenied(format!(
                "masked path `{}` is not a directory",
                target.display()
            )));
        }
        if sentinel.starts_with(&target) || target.starts_with(&sentinel) {
            return Err(OrbitError::PolicyDenied(format!(
                "sandbox mask sentinel `{}` overlaps the masked directory `{}`",
                sentinel.display(),
                target.display()
            )));
        }
        let alias = plan_alias(out, &target).or(host_alias(&mounts, &target)?);
        if let Some(alias) = alias {
            return Err(OrbitError::PolicyDenied(format!(
                "linux-bwrap cannot mask `{}`: the sandbox would also reach it at `{}`; \
                 refusing to start with the mask incomplete",
                target.display(),
                alias.display()
            )));
        }
        out.extend([
            "--ro-bind".to_string(),
            sentinel.display().to_string(),
            target.display().to_string(),
        ]);
        masked_dirs.push(target);
    }
    for file in &mask.files {
        let Some(file) = canonical_masked_file(file)? else {
            continue;
        };
        let masked_dir = masked_dirs.iter().find(|dir| file.starts_with(dir));
        let alias = plan_alias(out, &file)
            .or(host_alias(&mounts, &file)?)
            // A path under the same masked directory is hidden with it.
            .filter(|alias| !masked_dir.is_some_and(|dir| alias.starts_with(dir)));
        if let Some(alias) = alias {
            return Err(OrbitError::PolicyDenied(format!(
                "linux-bwrap cannot mask `{}`: the sandbox would also reach it at `{}`; \
                 refusing to start with the mask incomplete",
                file.display(),
                alias.display()
            )));
        }
        // A file inside a masked directory is already hidden, and the mount
        // point would no longer exist once the sentinel covers its parent.
        if masked_dir.is_some() {
            continue;
        }
        // `--dev-bind`, not `--ro-bind`: Bubblewrap mounts a plain bind
        // `nodev`, and opening a device node on a `nodev` mount fails with
        // `EACCES`, so the file would refuse to open instead of reading empty.
        out.extend([
            "--dev-bind".to_string(),
            "/dev/null".to_string(),
            file.display().to_string(),
        ]);
    }
    Ok(())
}

/// The physical path of a masked file, or `None` when nothing exists there to
/// hide. Anything other than a regular file refuses the plan, because a
/// `/dev/null` bind cannot stand in for it.
fn canonical_masked_file(file: &Path) -> Result<Option<PathBuf>, OrbitError> {
    let canonical = match file.canonicalize() {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::PolicyDenied(format!(
                "linux-bwrap cannot resolve masked file `{}`: {error}",
                file.display()
            )));
        }
    };
    if !canonical.is_file() {
        return Err(OrbitError::PolicyDenied(format!(
            "masked path `{}` is not a regular file",
            canonical.display()
        )));
    }
    Ok(Some(canonical))
}

/// A bind the plan itself makes from one path to another, whose source holds
/// the target or lies inside it: the stable toolchain aliases are the case.
pub(super) fn plan_alias(args: &[String], target: &Path) -> Option<PathBuf> {
    args.windows(3)
        .filter(|triple| matches!(triple[0].as_str(), "--bind" | "--ro-bind"))
        .filter(|triple| triple[1] != triple[2])
        .find_map(|triple| {
            let source = Path::new(&triple[1]);
            let destination = Path::new(&triple[2]);
            if let Ok(rest) = target.strip_prefix(source) {
                Some(destination.join(rest))
            } else if source.starts_with(target) {
                Some(destination.to_path_buf())
            } else {
                None
            }
        })
}

pub(super) fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let _id = fields.next()?;
            let _parent = fields.next()?;
            let device = fields.next()?.to_string();
            let root = PathBuf::from(unescape_mountinfo(fields.next()?));
            let mount_point = PathBuf::from(unescape_mountinfo(fields.next()?));
            Some(MountEntry {
                device,
                root,
                mount_point,
            })
        })
        .collect()
}

/// Mountinfo writes space, tab, newline and backslash as three-digit octal.
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..=index + 3]
                .iter()
                .all(|digit| (b'0'..=b'7').contains(digit))
        {
            let value = bytes[index + 1..=index + 3]
                .iter()
                .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A path outside the target through which the child would still reach the
/// target, part of it, or something mounted beneath it.
///
/// The mount holding the target decides its path inside the filesystem. A
/// mount beneath the target is hidden at its own mount point, so what it shows
/// is checked the same way. One this process cannot inspect is passed over:
/// the child runs as the same user and cannot read it either.
pub(super) fn host_alias(
    mounts: &[MountEntry],
    target: &Path,
) -> Result<Option<PathBuf>, OrbitError> {
    let Some((holder_index, holder)) = mounts
        .iter()
        .enumerate()
        .filter(|(_, entry)| target.starts_with(&entry.mount_point))
        .max_by_key(|(_, entry)| entry.mount_point.components().count())
    else {
        return Ok(None);
    };
    let Ok(below_holder) = target.strip_prefix(&holder.mount_point) else {
        return Ok(None);
    };
    if object_identity(target).is_none() {
        return Err(OrbitError::Execution(format!(
            "inspect masked directory `{}` for aliases",
            target.display()
        )));
    }
    let held = MountedView {
        mount: holder_index,
        device: &holder.device,
        inside: &join_below(&holder.root, below_holder),
        path: target,
    };
    let nested = mounts
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.mount_point != target && entry.mount_point.starts_with(target))
        .map(|(index, entry)| MountedView {
            mount: index,
            device: &entry.device,
            inside: &entry.root,
            path: &entry.mount_point,
        });
    Ok(std::iter::once(held)
        .chain(nested)
        .find_map(|view| second_path(mounts, &view, target)))
}

/// Another mount of the view's filesystem that shows it, or part of it,
/// outside the `hidden` directory.
///
/// A mount whose root is above the view shows all of it beneath its mount
/// point; one whose root is inside the view shows part of it. Each candidate is
/// confirmed by device and inode, so a mount point shadowed by a later mount
/// is not reported. Nothing is inspected unless the mount table names a
/// candidate.
fn second_path(mounts: &[MountEntry], view: &MountedView<'_>, hidden: &Path) -> Option<PathBuf> {
    let same = |first: &Path, second: &Path| {
        object_identity(first).is_some_and(|identity| object_identity(second) == Some(identity))
    };
    mounts
        .iter()
        .enumerate()
        .filter(|(index, entry)| {
            *index != view.mount
                && entry.device == view.device
                && !entry.mount_point.starts_with(hidden)
        })
        .find_map(|(_, entry)| {
            if let Ok(rest) = view.inside.strip_prefix(&entry.root) {
                let candidate = join_below(&entry.mount_point, rest);
                (!candidate.starts_with(hidden) && same(&candidate, view.path)).then_some(candidate)
            } else if let Ok(rest) = entry.root.strip_prefix(view.inside) {
                same(&entry.mount_point, &join_below(view.path, rest))
                    .then(|| entry.mount_point.clone())
            } else {
                None
            }
        })
}

/// `base` extended by `rest`. Joining an empty `rest` would add a trailing
/// slash, under which a regular file cannot be inspected.
fn join_below(base: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rest)
    }
}

#[cfg(unix)]
fn object_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;

    std::fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn object_identity(_path: &Path) -> Option<(u64, u64)> {
    None
}
