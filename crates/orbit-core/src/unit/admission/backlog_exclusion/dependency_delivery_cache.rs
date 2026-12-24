//! Reuse Git delivery evidence while the inputs to the history walk are current.
//! Each pass still selects its own completed prerequisites and current base.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_engine::{BaseSyncMode, DependencyDeliveryEvidence, DependencyDeliveryScan};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const MAX_CACHED_REPOSITORIES: usize = 16;

const MAX_CACHED_DEPENDENCIES: usize = 512;

static DELIVERY_EVIDENCE: Mutex<VecDeque<CachedEvidence>> = Mutex::new(VecDeque::new());

type RefDigest = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

/// Metadata proof for a base-only delivery entry (`other_refs` absent).
/// When every tracked file keeps its exact metadata and none of the
/// override files exist, `base_ref` resolves to the same commit without
/// opening the repository or re-reading `packed-refs`.
#[derive(Clone, Debug)]
struct BaseRefFastStamp {
    dot_git: FileStamp,
    common_dir: PathBuf,
    packed_refs: Option<FileStamp>,
    loose_ref: Option<FileStamp>,
}

impl BaseRefFastStamp {
    fn capture(root: &Path, common_dir: &Path, base_ref: &str) -> Option<Self> {
        let rel_ref = safe_ref_relative_path(base_ref)?;
        let dot_git = file_stamp(&root.join(".git")).ok()??;
        let loose_path = common_dir.join(rel_ref);
        let loose_ref = file_stamp(&loose_path).ok()?;
        if loose_ref.is_some() {
            // A symbolic ref points through another ref file we do not stamp;
            // keep it on the repository-open path.
            let content = fs::read(&loose_path).ok()?;
            if content.starts_with(b"ref:") {
                return None;
            }
        }
        let packed_refs = file_stamp(&common_dir.join("packed-refs")).ok()?;
        Some(Self {
            dot_git,
            common_dir: common_dir.to_path_buf(),
            packed_refs,
            loose_ref,
        })
    }

    fn is_current(&self, root: &Path, base_ref: &str) -> bool {
        let Some(rel_ref) = safe_ref_relative_path(base_ref) else {
            return false;
        };
        if file_stamp(&root.join(".git")).ok().flatten().as_ref() != Some(&self.dot_git) {
            return false;
        }
        let common = &self.common_dir;
        for forbidden in ["shallow", "reftable", "info/grafts", "refs/replace"] {
            if !matches!(common.join(forbidden).try_exists(), Ok(false)) {
                return false;
            }
        }
        if file_stamp(&common.join("packed-refs")).ok() != Some(self.packed_refs.clone()) {
            return false;
        }
        file_stamp(&common.join(rel_ref)).ok() == Some(self.loose_ref.clone())
    }
}

struct CachedEvidence {
    root: PathBuf,
    base_ref: String,
    base_sha: String,
    dependencies: BTreeSet<String>,
    other_refs: Option<RefDigest>,
    base_fast_stamp: Option<BaseRefFastStamp>,
    evidence: Arc<DependencyDeliveryEvidence>,
}

pub(super) fn read(
    env: &EnvSnapshot,
    root: &Path,
    base: &str,
    mode: BaseSyncMode,
    dependencies: &BTreeSet<String>,
) -> Result<Option<Arc<DependencyDeliveryEvidence>>, OrbitError> {
    let Some(base_ref) = DependencyDeliveryScan::base_ref(base, mode) else {
        return Ok(None);
    };
    if let Some((fast_stamp, evidence)) = fast_cached_candidate(root, &base_ref, dependencies)
        && fast_stamp.is_current(root, &base_ref)
    {
        return Ok(Some(evidence));
    }
    let repo = open_for_cache(root);
    let base_sha = repo.as_ref().and_then(|repo| ref_commit(repo, &base_ref));
    if let Some(repo) = &repo
        && let Some(base_sha) = &base_sha
        && let Some((other_refs, evidence)) = cached(root, &base_ref, base_sha, dependencies)
        && other_refs.is_none_or(|expected| all_refs_stamp(repo) == Some(expected))
    {
        return Ok(Some(evidence));
    }

    let Some(scan) =
        DependencyDeliveryScan::read(env, root, base_ref.clone(), dependencies.clone())?
    else {
        return Ok(None);
    };
    let same_base = base_sha.as_deref() == Some(scan.base_sha());
    let needs_other_refs = scan.needs_other_refs();
    let other_refs = if same_base && needs_other_refs {
        repo.as_ref().and_then(all_refs_stamp)
    } else {
        None
    };
    let evidence = Arc::new(scan.read_other_refs(env, root)?);
    if same_base
        && let Some(repo) = open_for_cache(root)
        && ref_commit(&repo, &base_ref) == base_sha
        && (!needs_other_refs
            || other_refs.is_some_and(|expected| all_refs_stamp(&repo) == Some(expected)))
        && dependencies.len() <= MAX_CACHED_DEPENDENCIES
        && let Some(base_sha) = base_sha
    {
        let base_fast_stamp = if other_refs.is_none() {
            BaseRefFastStamp::capture(root, repo.commondir(), &base_ref)
        } else {
            None
        };
        if let Ok(mut entries) = DELIVERY_EVIDENCE.lock() {
            entries.retain(|entry| entry.root != root || entry.base_ref != base_ref);
            entries.push_front(CachedEvidence {
                root: root.to_owned(),
                base_ref,
                base_sha,
                dependencies: dependencies.clone(),
                other_refs,
                base_fast_stamp,
                evidence: Arc::clone(&evidence),
            });
            entries.truncate(MAX_CACHED_REPOSITORIES);
        }
    }
    Ok(Some(evidence))
}

fn fast_cached_candidate(
    root: &Path,
    base_ref: &str,
    dependencies: &BTreeSet<String>,
) -> Option<(BaseRefFastStamp, Arc<DependencyDeliveryEvidence>)> {
    let entries = DELIVERY_EVIDENCE.lock().ok()?;
    let entry = entries.iter().find(|entry| {
        entry.root == root
            && entry.base_ref == base_ref
            && entry.dependencies == *dependencies
            && entry.other_refs.is_none()
    })?;
    let fast_stamp = entry.base_fast_stamp.as_ref()?.clone();
    Some((fast_stamp, Arc::clone(&entry.evidence)))
}

fn file_stamp(path: &Path) -> std::io::Result<Option<FileStamp>> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Ok(Some(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    }))
}

fn safe_ref_relative_path(base_ref: &str) -> Option<&Path> {
    let path = Path::new(base_ref);
    if !base_ref.starts_with("refs/") {
        return None;
    }
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(path)
}

fn cached(
    root: &Path,
    base_ref: &str,
    base_sha: &str,
    dependencies: &BTreeSet<String>,
) -> Option<(Option<RefDigest>, Arc<DependencyDeliveryEvidence>)> {
    let entries = DELIVERY_EVIDENCE.lock().ok()?;
    let entry = entries.iter().find(|entry| {
        entry.root == root
            && entry.base_ref == base_ref
            && entry.base_sha == base_sha
            && entry.dependencies == *dependencies
    })?;
    Some((entry.other_refs, Arc::clone(&entry.evidence)))
}

fn open_for_cache(root: &Path) -> Option<git2::Repository> {
    tracing::trace!(
        target: "orbit.core.dependency_delivery",
        "open git repository for delivery cache"
    );
    let repo = git2::Repository::open(root).ok()?;
    // A history rewrite without a ref move makes the commit id alone
    // insufficient. Keep the Git read on repos with these overrides or
    // formats libgit2 cannot inspect.
    let common = repo.commondir();
    if repo.is_shallow()
        || common.join("reftable").try_exists().ok()?
        || common.join("info/grafts").try_exists().ok()?
        || common.join("refs/replace").try_exists().ok()?
    {
        return None;
    }
    match fs::read(common.join("packed-refs")) {
        Ok(data) => {
            if data.split(|byte| *byte == b'\n').any(|line| {
                line.split(|byte| *byte == b' ')
                    .nth(1)
                    .is_some_and(|name| name.starts_with(b"refs/replace/"))
            }) {
                return None;
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(repo)
}

fn ref_commit(repo: &git2::Repository, base_ref: &str) -> Option<String> {
    let reference = repo.find_reference(base_ref).ok()?;
    Some(reference.peel_to_commit().ok()?.id().to_string())
}

/// An absent marker or a delivery on another branch also depends on the
/// tips walked by `git log --all`. Include the linked worktree HEADs, which
/// Git walks even when detached. Worktree-private refs use the uncached path.
fn all_refs_stamp(repo: &git2::Repository) -> Option<RefDigest> {
    tracing::trace!(
        target: "orbit.core.dependency_delivery",
        "stamp git refs"
    );
    let mut hash = Sha256::new();
    for reference in repo.references().ok()? {
        let reference = reference.ok()?;
        let target = match reference.target() {
            Some(target) => target,
            None => reference.resolve().ok()?.target()?,
        };
        hash.update(reference.name_bytes());
        hash.update([0]);
        hash.update(target.as_bytes());
    }
    let common = repo.commondir();
    hash.update([0]);
    hash.update(fs::read(common.join("HEAD")).ok()?);
    let worktrees = match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(hash.finalize().into()),
        Err(_) => return None,
    };
    let mut worktrees = worktrees.collect::<Result<Vec<_>, _>>().ok()?;
    worktrees.sort_unstable_by_key(fs::DirEntry::file_name);
    for entry in worktrees {
        let dir = entry.path();
        if !entry.file_type().ok()?.is_dir() || dir.join("refs").try_exists().ok()? {
            return None;
        }
        hash.update([0]);
        hash.update(entry.file_name().as_encoded_bytes());
        hash.update([0]);
        hash.update(fs::read(dir.join("HEAD")).ok()?);
    }
    Some(hash.finalize().into())
}
