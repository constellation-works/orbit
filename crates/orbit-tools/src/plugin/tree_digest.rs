//! Content digests that bind a plugin's grant to the code it was given for.

use orbit_common::OrbitError;
use orbit_common::fs::io::open_read_only_no_follow;
use orbit_types::identity::lower_hex;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Domain separator, so no other Orbit digest shares this preimage.
const TREE_DIGEST_DOMAIN: &[u8] = b"orbit.plugin.files.v1\n";

/// `sha256:<hex>` over every file under `root`: its relative path, whether
/// it is executable, and its bytes, in path order.
///
/// Each field is framed by its length, so moving bytes between a name and a
/// body changes the digest. Nothing is followed or skipped: a symbolic link
/// or special file is an error, because its content is not in the folder.
/// Empty directories carry no code and are not covered.
pub fn plugin_tree_digest(root: &Path) -> Result<String, OrbitError> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|error| io_error("read", &dir, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error("read", &dir, &error))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|error| io_error("stat", &path, &error))?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                files.push(path);
            } else {
                return Err(not_regular(&path));
            }
        }
    }
    // `Path` orders by component; the digest needs one total order over the
    // same bytes it hashes.
    files.sort_by(|left, right| path_bytes(left).cmp(path_bytes(right)));

    let mut hasher = Sha256::new();
    hasher.update(TREE_DIGEST_DOMAIN);
    for path in files {
        hash_tree_file(root, &path, &mut hasher)?;
    }
    Ok(format!("sha256:{}", lower_hex(hasher.finalize())))
}

/// `sha256:<hex>` of one program file outside the plugin's folder.
pub fn plugin_program_digest(path: &Path) -> std::io::Result<String> {
    let file = open_read_only_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    let (_, digest) = hash_file(file)?;
    Ok(format!("sha256:{}", lower_hex(digest)))
}

fn hash_tree_file(root: &Path, path: &Path, hasher: &mut Sha256) -> Result<(), OrbitError> {
    let relative: PathBuf = path
        .strip_prefix(root)
        .map_err(|_| not_regular(path))?
        .to_path_buf();
    let file = open_read_only_no_follow(path).map_err(|error| io_error("open", path, &error))?;
    // The open file, not its name, is what is checked and read, so a file
    // swapped after the walk cannot be hashed as something else.
    let metadata = file
        .metadata()
        .map_err(|error| io_error("stat", path, &error))?;
    if !metadata.is_file() {
        return Err(not_regular(path));
    }
    let (length, body) = hash_file(file).map_err(|error| io_error("read", path, &error))?;
    let name = path_bytes(&relative);
    hasher.update((name.len() as u64).to_be_bytes());
    hasher.update(name);
    hasher.update([u8::from(is_executable(&metadata))]);
    hasher.update(length.to_be_bytes());
    hasher.update(body);
    Ok(())
}

fn hash_file(mut file: File) -> std::io::Result<(u64, [u8; 32])> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok((length, hasher.finalize().into()));
        }
        length += read as u64;
        hasher.update(&buffer[..read]);
    }
}

fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

fn io_error(action: &str, path: &Path, error: &std::io::Error) -> OrbitError {
    OrbitError::Io(format!("{action} plugin file {}: {error}", path.display()))
}

fn not_regular(path: &Path) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "plugin folder holds {}, which is not a regular file",
        path.display()
    ))
}
