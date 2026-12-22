//! Pre-approved lines (operator acts §5.1): a `free_form` act whose line
//! matches a live `[[acts.allow]]` entry is settled in the call that raised
//! it, with no press.
//!
//! The raise records the act request as usual; then, with no lock held,
//! [`ActAllows::settle_raise`] reads the host's list. The request settles only
//! when every check passes: its recommended option carries exactly one act,
//! a `free_form` line naming no `ORBIT_*` variable; the line is plain and its
//! words match an entry for its exact directory; that entry asks for no
//! approval; the checkout is on the entry's `branch` and clean when the
//! entry names one; and the caller is the one the entry's `by` names. Any
//! other request stays open and waits for its approval. An entry that asks
//! for a council reading waits for the operator's press: no council approves
//! a pre-approved line yet.
//!
//! The answer is written by `act:allow`, an automation actor, and records the
//! entry and the matched words. The act's run is the one an approval starts
//! (§4.3): its step reads the entry again before it spawns, and runs the
//! words directly, with no shell.

use orbit_common::fs::git::{CheckoutGit, CurrentBranchStatus};
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_config::{ActAllowEntry, AllowApproval, AllowBy};
use orbit_types::task::{
    ActAllowCitation, DecisionAct, DecisionGate, DecisionRequest, DecisionRequestState, FreeFormAct,
};
use std::path::Path;

use super::approval::host_acts;
use crate::app::port::TaskJob;
use crate::app::task::TaskDispatchPort;
use crate::runtime::Base;
use crate::runtime::Run;

/// The index entry flag `git update-index --assume-unchanged` sets
/// (`GIT_INDEX_ENTRY_VALID`).
const ASSUME_UNCHANGED: u16 = 0x8000;

/// The extended index entry flag `git update-index --skip-worktree` sets
/// (`GIT_INDEX_ENTRY_SKIP_WORKTREE`).
const SKIP_WORKTREE: u16 = 1 << 14;

/// Who raised an act, as an entry's `by` reads it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ActRaiser<'a> {
    /// The mandate task of the resident cycle whose brokered call raised the
    /// act, when that mandate lives in the workspace the raise writes to.
    /// `None` for any other caller, including a cycle's cross-workspace
    /// call.
    pub(crate) resident_mandate: Option<&'a str>,
}

/// A line a live entry releases with no press, short of who raised it.
pub(crate) struct AllowedLine {
    /// The entry the line matches first.
    pub(crate) entry: ActAllowEntry,
    /// The line's words: what runs.
    pub(crate) words: Vec<String>,
}

/// What an in-process read of a checkout's working tree found.
#[derive(Debug, PartialEq, Eq)]
enum WorktreeState {
    /// Nothing tracked differs from `HEAD` and no untracked file is present.
    Clean,
    /// A tracked change or an untracked, non-ignored file.
    Changed,
    /// Git would need to start a program, or read a submodule, to tell.
    Undecidable(String),
}

/// The pre-approved lines' flows over one runtime: settling a raise and
/// recording its answer as `act:allow`.
pub(crate) struct ActAllows<'rt>(pub(crate) &'rt Run);

impl ActAllows<'_> {
    /// Settle the act request a raise just returned as `act:allow` when its
    /// line matches a live entry the raiser may use; otherwise return it
    /// unchanged, open and waiting for its approval. A settlement that fails
    /// to record also leaves it open.
    pub(super) fn settle_raise(
        &self,
        request: DecisionRequest,
        raiser: ActRaiser<'_>,
    ) -> DecisionRequest {
        let Some((answer_id, act)) = sole_free_form_act(&request) else {
            return request;
        };
        let checkout = || TaskJob(self.0).free_form_checkout_git(&act.cwd);
        let allowed = match live_allowed_line(self.0.base(), &act.command, &act.cwd, checkout)
            .and_then(|allowed| {
                self.by_admits(&allowed.entry, act, raiser)
                    .map(|()| allowed)
            }) {
            Ok(allowed) => allowed,
            Err(why) => {
                tracing::debug!(
                    request = %request.id,
                    "the raised line waits for its approval: {why}"
                );
                return request;
            }
        };
        let by_resident = self.resident_admits(&allowed.entry, act, raiser).is_ok();
        let citation = ActAllowCitation {
            entry: allowed.entry.name(),
            pattern: allowed.entry.line.clone(),
            line: act.command.clone(),
            words: allowed.words,
            timeout_seconds: allowed.entry.timeout_seconds.unwrap_or(act.timeout_seconds),
            by_resident,
        };
        let digest = act.digest.clone();
        let answer_id = answer_id.to_string();
        let settled = self.answer(&request.id, &answer_id, citation, |fresh| {
            // The request is read again under the holder's lock: settle only the
            // act that was matched.
            if sole_free_form_act(fresh)
                .is_some_and(|(id, act)| id == answer_id && act.digest == digest)
            {
                Ok(())
            } else {
                Err(OrbitError::decision_refused(
                    DecisionRefusalCode::RequestSuperseded,
                    format!(
                        "decision request `{}` changed before its pre-approved line settled",
                        fresh.id
                    ),
                ))
            }
        });
        match settled {
            Ok(settled) => settled,
            Err(error) => {
                tracing::warn!(
                    request = %request.id,
                    "a pre-approved line could not settle its request, which waits for its approval: {error}"
                );
                request
            }
        }
    }

    /// Whether the entry's `by` admits `raiser` for `act`. `resident`: a
    /// resident cycle's brokered call whose mandate is in the workspace the act
    /// was raised in, with the line's directory in that workspace's own checkout
    /// or linked worktree.
    fn by_admits(
        &self,
        entry: &ActAllowEntry,
        act: &FreeFormAct,
        raiser: ActRaiser<'_>,
    ) -> Result<(), String> {
        match entry.by {
            AllowBy::Any => Ok(()),
            AllowBy::Resident => self.resident_admits(entry, act, raiser),
        }
    }

    /// Whether `raiser` is a resident of the checkout's workspace for `act`,
    /// as `by = "resident"` asks of `entry`.
    fn resident_admits(
        &self,
        entry: &ActAllowEntry,
        act: &FreeFormAct,
        raiser: ActRaiser<'_>,
    ) -> Result<(), String> {
        if raiser.resident_mandate.is_none() {
            return Err(format!(
                "`{}` is for a resident of the checkout's workspace, and the act was raised by another caller",
                entry.name()
            ));
        }
        if TaskJob(self.0).free_form_cwd_in_own_checkout(&act.cwd)? {
            Ok(())
        } else {
            Err(format!(
                "`{}` is for a resident of the checkout's workspace, and the line's directory is in another workspace's checkout",
                entry.name()
            ))
        }
    }
}

/// The live `[[acts.allow]]` entry that releases `command` in `cwd` with no
/// press now, or why none does. It reads the host's global list and the
/// checkout as they are: the raise calls it before settling, and the act's
/// step again before it spawns. `checkout` resolves the checkout `cwd` sits
/// in, for an entry that names a branch.
pub(crate) fn live_allowed_line(
    rt: &Base,
    command: &str,
    cwd: &str,
    checkout: impl FnOnce() -> Result<CheckoutGit, String>,
) -> Result<AllowedLine, String> {
    // A line that names the operator override, or any other Orbit variable,
    // is the operator's to press: no entry settles it.
    if command.contains("ORBIT_") {
        return Err("the line names an ORBIT_* variable, so no entry settles it".to_string());
    }
    let acts = host_acts(rt)
        .map_err(|error| format!("the host's `[[acts.allow]]` list could not be read: {error}"))?;
    let check = acts.allow.check(command, Path::new(cwd));
    let (Some(entry), Some(words)) = (check.entry, check.words) else {
        return Err(check
            .reason
            .unwrap_or_else(|| "the line matches no entry".to_string()));
    };
    // The raw-string guard above misses shell-quoted or backslash-escaped
    // spellings that parse to the same words (e.g. `ORB\IT_OPERATOR=1` or
    // `'ORB''IT_OPERATOR=1'`), so reject any parsed word that names an
    // Orbit variable too.
    if words.iter().any(|word| word.contains("ORBIT_")) {
        return Err("the line names an ORBIT_* variable, so no entry settles it".to_string());
    }
    if let AllowApproval::Council(approval) = entry.approval {
        return Err(format!(
            "`{}` asks for `{approval}` approval of each use, so the line waits for its approval",
            entry.name()
        ));
    }
    if let Some(branch) = entry.branch.as_deref() {
        let checkout = checkout().map_err(|why| {
            format!(
                "`{}` needs a checkout of the registered repository, and {why}",
                entry.name()
            )
        })?;
        checkout_on_clean_branch(rt, &checkout, branch)
            .map_err(|why| format!("`{}` needs {why}", entry.name()))?;
    }
    Ok(AllowedLine { entry, words })
}

/// Whether `checkout` is on `branch` with nothing uncommitted; otherwise
/// what it lacks. Git reads only the checkout's verified directories.
fn checkout_on_clean_branch(rt: &Base, checkout: &CheckoutGit, branch: &str) -> Result<(), String> {
    let env = rt.env();
    match checkout.current_branch(env) {
        Ok(CurrentBranchStatus::Named(current)) if current == branch => {}
        Ok(CurrentBranchStatus::Named(current)) => {
            return Err(format!(
                "the checkout on `{branch}`, and it is on `{current}`"
            ));
        }
        Ok(CurrentBranchStatus::DetachedHead | CurrentBranchStatus::NoCurrentBranch) => {
            return Err(format!(
                "the checkout on `{branch}`, and it is on no branch"
            ));
        }
        Err(error) => {
            return Err(format!(
                "the checkout's branch, which could not be read: {error}"
            ));
        }
    }
    match worktree_state(checkout) {
        Ok(WorktreeState::Clean) => Ok(()),
        Ok(WorktreeState::Changed) => Err(format!(
            "a clean checkout on `{branch}`, and it has uncommitted changes"
        )),
        Ok(WorktreeState::Undecidable(why)) => Err(format!(
            "a clean checkout on `{branch}`, and whether it is clean cannot be told without \
             starting a program: {why}"
        )),
        Err(error) => Err(format!(
            "a clean checkout on `{branch}`, and its state could not be read: {error}"
        )),
    }
}

/// Whether `checkout`'s working tree and index match `HEAD`, read in process
/// through libgit2 on the two directories [`CheckoutGit::verify`] proved, as
/// `git status` reports it: ignored files do not count, untracked ones do,
/// and line endings, file modes and case follow the repository's config.
///
/// libgit2 starts no program here. It registers only its built-in `crlf` and
/// `ident` filters (`libgit2/src/libgit2/filter.c`, `git_filter_global_init`),
/// has no fsmonitor or hook support, and its only process spawn is the SSH
/// exec transport (`libgit2/src/libgit2/transports/ssh_exec.c`). Where that
/// makes its answer differ from Git's, the state is undecidable rather than
/// clean: a submodule, whose own state is a second repository, an
/// assume-unchanged or skip-worktree entry, whose file Git does not look at,
/// and a changed
/// or racily-clean path whose `filter` attribute names a configured external
/// driver, which Git would run and libgit2 skips.
fn worktree_state(checkout: &CheckoutGit) -> Result<WorktreeState, git2::Error> {
    let mut repo = git2::Repository::open_ext(
        checkout.git_dir(),
        git2::RepositoryOpenFlags::NO_SEARCH,
        std::iter::empty::<&std::ffi::OsStr>(),
    )?;
    repo.set_workdir(checkout.work_tree(), false)?;
    let index = repo.index()?;
    if let Some(entry) = index.iter().find(|entry| entry.mode & 0o170000 == 0o160000) {
        return Ok(WorktreeState::Undecidable(format!(
            "it has a submodule at `{}`",
            String::from_utf8_lossy(&entry.path)
        )));
    }
    // Git is told not to look at an assume-unchanged (`GIT_INDEX_ENTRY_VALID`)
    // or skip-worktree entry's working-tree file, so its state cannot be told.
    if let Some(entry) = index.iter().find(|entry| {
        entry.flags & ASSUME_UNCHANGED != 0 || entry.flags_extended & SKIP_WORKTREE != 0
    }) {
        return Ok(WorktreeState::Undecidable(format!(
            "`{}` is marked assume-unchanged or skip-worktree, so Git does not look at it",
            String::from_utf8_lossy(&entry.path)
        )));
    }
    let config = repo.config()?;
    let external_filter = |path: &Path| -> Result<Option<String>, git2::Error> {
        let value = repo.get_attr(path, "filter", git2::AttrCheckFlags::FILE_THEN_INDEX)?;
        let git2::AttrValue::String(driver) = git2::AttrValue::from_string(value) else {
            return Ok(None);
        };
        let configured = |key: &str| config.get_entry(&format!("filter.{driver}.{key}")).is_ok();
        Ok((configured("clean") || configured("process")).then(|| driver.to_string()))
    };
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .exclude_submodules(true)
        // The comparison below needs the time Git last wrote the index.
        .update_index(false);
    let statuses = repo.statuses(Some(&mut options))?;
    for status in statuses.iter() {
        let path = String::from_utf8_lossy(status.path_bytes()).into_owned();
        if let Some(driver) = external_filter(Path::new(&path))? {
            return Ok(WorktreeState::Undecidable(format!(
                "`{path}` changed and its `filter` attribute names the external driver `{driver}`"
            )));
        }
    }
    if !statuses.is_empty() {
        return Ok(WorktreeState::Changed);
    }
    // A path written in the same second as the index cannot be judged from
    // its stat data, so both Git and libgit2 read its content; only Git runs
    // its clean filter first.
    let index_written = std::fs::metadata(repo.path().join("index"))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    if let Some(written) = index_written {
        for entry in index.iter() {
            let modified = std::time::Duration::new(
                u64::try_from(entry.mtime.seconds()).unwrap_or(0),
                entry.mtime.nanoseconds(),
            );
            if modified < written {
                continue;
            }
            let path = String::from_utf8_lossy(&entry.path).into_owned();
            if let Some(driver) = external_filter(Path::new(&path))? {
                return Ok(WorktreeState::Undecidable(format!(
                    "`{path}` may have changed since the index was written and its `filter` \
                     attribute names the external driver `{driver}`"
                )));
            }
        }
    }
    Ok(WorktreeState::Clean)
}

/// The one `free_form` act `request` would settle with no press, with the
/// answer that carries it: its recommended option, the only one with acts,
/// carrying that act alone.
fn sole_free_form_act(request: &DecisionRequest) -> Option<(&str, &FreeFormAct)> {
    if request.gate != DecisionGate::ActRequest || request.state != DecisionRequestState::Open {
        return None;
    }
    let mut with_acts = request
        .answers
        .iter()
        .filter(|answer| !answer.acts.is_empty());
    let answer = with_acts.next()?;
    if with_acts.next().is_some() || request.recommended.as_deref() != Some(answer.id.as_str()) {
        return None;
    }
    match answer.acts.as_slice() {
        [DecisionAct::FreeForm(act)] => Some((answer.id.as_str(), act)),
        _ => None,
    }
}
