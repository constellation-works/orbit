//! The Git identities Orbit commits under: one scheme,
//! `orbit[<model>] <<role>@orbit.invalid>` (`orbit <<role>@orbit.invalid>`
//! without a model), from [`orbit_types::workflow::orbit_identity`].

use orbit_types::task::Task;
use orbit_types::workflow::{CommitRole, Trailer, TrailerKey, orbit_identity};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct GitAuthor {
    name: String,
    email: String,
}

impl GitAuthor {
    pub(super) fn new(name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            email: email.into(),
        }
    }

    /// Orbit itself: every workflow commit's committer.
    pub(super) fn orbit() -> Self {
        role_author(CommitRole::Orbit, None)
    }

    /// The implementer whose resolved crew model made the change.
    pub(super) fn resolved_model(model: &str) -> Self {
        role_author(CommitRole::Implementer, Some(model))
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn email(&self) -> &str {
        &self.email
    }

    pub(super) fn spec(&self) -> String {
        format!("{} <{}>", self.name, self.email)
    }

    pub(super) fn co_author_trailer(&self) -> Trailer {
        Trailer::new(TrailerKey::CoAuthoredBy, self.spec())
    }
}

/// The identity a role commits under, as `GitAuthor`.
pub(super) fn role_author(role: CommitRole, model: Option<&str>) -> GitAuthor {
    let (name, email) = orbit_identity(role, model);
    GitAuthor::new(name, email)
}

/// The reviewer's own identity [ORB-11333]. Repair commits are never
/// amended into implementer commits; this author is what keeps the two
/// distinguishable through squash and rebase evidence. The name carries the
/// reviewer's resolved model [ORB-16768].
pub(super) fn reviewer_author(reviewer_model: &str) -> GitAuthor {
    role_author(CommitRole::Reviewer, Some(reviewer_model))
}

/// The author of a step recovery's working-tree repair, which Orbit commits
/// for the agent: the recovery sandbox keeps Git metadata read-only. The
/// name carries the recovery activity's resolved crew model [ORB-16768].
pub(super) fn recovery_author(recovery_model: Option<&str>) -> GitAuthor {
    role_author(CommitRole::Recovery, recovery_model)
}

/// The implementer identity of a task, from `implemented_by`.
pub(super) fn git_author_for_task(task: &Task) -> Option<GitAuthor> {
    let implemented_by = task.implemented_by.as_deref()?.trim();
    (!implemented_by.is_empty()).then(|| role_author(CommitRole::Implementer, Some(implemented_by)))
}

/// The author and co-authors of a commit delivering `tasks`: their one
/// implementer, or Orbit with every distinct implementer as a co-author.
pub(super) fn commit_author_for_tasks(tasks: &[Task]) -> (Option<GitAuthor>, Vec<GitAuthor>) {
    let authors = tasks
        .iter()
        .filter_map(git_author_for_task)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();

    match authors.as_slice() {
        [] => (None, Vec::new()),
        [author] => (Some(author.clone()), Vec::new()),
        _ => (Some(GitAuthor::orbit()), authors),
    }
}
