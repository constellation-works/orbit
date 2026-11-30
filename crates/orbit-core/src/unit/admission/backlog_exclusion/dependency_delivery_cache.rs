//! Reuse Git delivery evidence while the inputs to the history walk are current.
//! Each pass still selects its own completed prerequisites and current base.

use orbit_common::{Env, OrbitError};
use orbit_engine::{BaseSyncMode, DependencyDeliveryEvidence, DependencyDeliveryScan};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_CACHED_REPOSITORIES: usize = 16;

const MAX_CACHED_DEPENDENCIES: usize = 512;

static DELIVERY_EVIDENCE: Mutex<VecDeque<CachedEvidence>> = Mutex::new(VecDeque::new());

type RefDigest = [u8; 32];

struct CachedEvidence {
    root: PathBuf,
    base_ref: String,
    base_sha: String,
    dependencies: BTreeSet<String>,
    other_refs: Option<RefDigest>,
    evidence: Arc<DependencyDeliveryEvidence>,
}

pub(super) fn read(
    env: &Env,
    root: &Path,
    base: &str,
    mode: BaseSyncMode,
    dependencies: &BTreeSet<String>,
) -> Result<Option<Arc<DependencyDeliveryEvidence>>, OrbitError> {
    let Some(base_ref) = DependencyDeliveryScan::base_ref(base, mode) else {
        return Ok(None);
    };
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
        && let Ok(mut entries) = DELIVERY_EVIDENCE.lock()
    {
        entries.retain(|entry| entry.root != root || entry.base_ref != base_ref);
        entries.push_front(CachedEvidence {
            root: root.to_owned(),
            base_ref,
            base_sha,
            dependencies: dependencies.clone(),
            other_refs,
            evidence: Arc::clone(&evidence),
        });
        entries.truncate(MAX_CACHED_REPOSITORIES);
    }
    Ok(Some(evidence))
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
