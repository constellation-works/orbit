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

use orbit_common::fs::git::{CurrentBranchStatus, current_branch, run_git};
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
        let allowed =
            match live_allowed_line(self.0.base(), &act.command, &act.cwd).and_then(|allowed| {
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
/// step again before it spawns.
pub(crate) fn live_allowed_line(
    rt: &Base,
    command: &str,
    cwd: &str,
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
        checkout_on_clean_branch(rt, Path::new(cwd), branch)
            .map_err(|why| format!("`{}` needs {why}", entry.name()))?;
    }
    Ok(AllowedLine { entry, words })
}

/// Whether the checkout at `cwd` is on `branch` with nothing uncommitted;
/// otherwise what it lacks.
fn checkout_on_clean_branch(rt: &Base, cwd: &Path, branch: &str) -> Result<(), String> {
    let env = rt.env();
    match current_branch(env, cwd) {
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
    match run_git(env, cwd, &["status", "--porcelain"]) {
        Ok(status) if status.success && status.stdout.trim().is_empty() => Ok(()),
        Ok(status) if status.success => Err(format!(
            "a clean checkout on `{branch}`, and it has uncommitted changes"
        )),
        Ok(status) => Err(format!(
            "a clean checkout on `{branch}`, and `git status` failed: {}",
            status.stderr.trim()
        )),
        Err(error) => Err(format!(
            "a clean checkout on `{branch}`, and `git status` could not run: {error}"
        )),
    }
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
