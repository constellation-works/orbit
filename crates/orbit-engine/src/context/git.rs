//! Capabilities for inspecting a checkout and publishing a validated branch.

use orbit_common::OrbitError;
use orbit_types::workflow::EngineDeterministicAction;
use serde_json::Value;
use std::path::Path;

/// The namespace a carried candidate ref lives under on `origin`.
pub(crate) const CANDIDATE_REF_PREFIX: &str = "refs/orbit/candidates/";

/// Repository facts. Status preserves NULs and non-UTF-8 path bytes.
pub trait Reader: Send + Sync {
    fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError>;
    fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError>;

    /// The paths `head` changes since it forked from `base`. A rename lists
    /// both its paths.
    fn changed_paths(
        &self,
        workspace: &Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError>;

    /// The commit `origin` reports for exactly `reference`, or `None` when it
    /// has no such ref. `purpose` names the caller in a failure.
    fn remote_ref(
        &self,
        workspace: &Path,
        reference: &str,
        purpose: &str,
    ) -> Result<Option<String>, OrbitError>;
}

/// A lease can require that the remote ref is absent.
pub enum Lease<'a> {
    None,
    Expect(Option<&'a str>),
}

/// Only the publication action constructs a push after its admission checks.
pub struct Push<'a> {
    pub(crate) workspace: &'a Path,
    pub(crate) branch: &'a str,
    pub(crate) expected_local_sha: Option<&'a str>,
    pub(crate) lease: Lease<'a>,
    pub(crate) forge_retry: Option<&'a Value>,
    pub(crate) run_id: Option<&'a str>,
}

impl<'a> Push<'a> {
    /// The caller's run when supplied. The adapter verifies its own binding.
    pub fn run_id(&self) -> Option<&'a str> {
        self.run_id
    }
}

/// Preserve the provider's retry evidence exactly in the step record.
pub struct PushResult {
    pub attempts: Value,
    pub waited_ms: Value,
}

/// The only remote change required by branch publication.
pub trait Writer: Send + Sync {
    fn push(&self, request: Push<'_>) -> Result<PushResult, OrbitError>;
}

/// A staging or commit operation selected by the engine for one checkout.
/// Only the commit workflow can supply the operation and its attribution.
pub struct IndexWrite<'a> {
    pub(crate) workspace: &'a Path,
    pub(crate) change: orbit_exec::git::IndexChange<'a>,
    pub(crate) timeout_ms: u64,
}

impl IndexWrite<'_> {
    /// Use the delivery environment selected by the adapter after authorization.
    pub fn execute(self, env: &orbit_common::EnvSnapshot) -> Result<(), OrbitError> {
        self.change.execute(env, self.workspace, self.timeout_ms)
    }
}

/// A commit workflow can change the index and record a commit, never push a branch.
pub trait IndexWriter: Send + Sync {
    fn write_index(&self, request: IndexWrite<'_>) -> Result<(), OrbitError>;
}

/// One validated rebase step. Its caller interprets conflicts and timeouts.
pub struct RewriteRequest<'a> {
    pub(crate) workspace: &'a Path,
    pub(crate) action: orbit_exec::git::Rewrite<'a>,
    pub(crate) timeout_ms: u64,
    /// `(name, email)` applied as the committer when `action` rebases onto a
    /// base. Absent for abort and reset, which do not record commits.
    pub(crate) committer: Option<(&'a str, &'a str)>,
}

impl RewriteRequest<'_> {
    /// Preserve a failed Git exit for the caller's recovery decision.
    pub fn execute(
        self,
        env: &orbit_common::EnvSnapshot,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError> {
        self.action
            .execute(env, self.workspace, self.timeout_ms, self.committer)
    }
}

/// A rebase workflow cannot stage, commit or publish.
pub trait Rewriter: Send + Sync {
    fn rewrite(
        &self,
        request: RewriteRequest<'_>,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError>;
}

/// Local integration has no general command, index or publication operation.
///
/// An `Integrator` (including a test fixture driving the public engine
/// actions) reads the step through [`IntegrationRequest::step`] to decide
/// how to run it; `execute` remains the only way to run it for real.
#[derive(Clone, Copy)]
pub enum IntegrationStep<'a> {
    /// Check out `base`, optionally recreated at `start`.
    Checkout {
        /// Branch to check out.
        base: &'a str,
        /// Commit to recreate the branch at, when given.
        start: Option<&'a str>,
    },
    /// Fast-forward the checkout to the named commit.
    FastForward(&'a str),
    /// Merge `target` with `message` into the checkout.
    MergeRemote {
        /// Merge commit message.
        message: &'a str,
        /// Commit to merge.
        target: &'a str,
    },
    /// Rebase the checkout onto the named commit.
    Rebase(&'a str),
    /// Abort a merge in progress in the checkout.
    AbortMerge,
    /// Abort a rebase in progress in the checkout.
    AbortRebase,
}

impl<'a> IntegrationStep<'a> {
    pub(crate) fn args(self) -> Vec<&'a str> {
        match self {
            Self::Checkout { base, start: None } => vec!["checkout", "--no-overwrite-ignore", base],
            Self::Checkout {
                base,
                start: Some(commit),
            } => {
                vec!["checkout", "--no-overwrite-ignore", "-B", base, commit]
            }
            Self::FastForward(target) => {
                vec!["merge", "--ff-only", "--no-overwrite-ignore", target]
            }
            Self::MergeRemote { message, target } => {
                vec!["merge", "--no-edit", "-m", message, target]
            }
            Self::Rebase(target) => vec!["rebase", target],
            Self::AbortMerge => vec!["merge", "--abort"],
            Self::AbortRebase => vec!["rebase", "--abort"],
        }
    }
}

/// Only the local integration driver constructs a request. No general command
/// interface is exposed to the holder of an integration capability.
pub struct IntegrationRequest<'a> {
    pub(crate) action: EngineDeterministicAction,
    pub(crate) workspace: &'a Path,
    pub(crate) step: IntegrationStep<'a>,
    pub(crate) timeout_ms: u64,
    /// `(name, email)` for a step that records a commit: applied as the
    /// committer when `step` rebases, and as author and committer when it
    /// merges. Other steps leave it empty.
    pub(crate) committer: Option<(&'a str, &'a str)>,
}

impl<'a> IntegrationRequest<'a> {
    /// The calling action identifies the operation in authorization failures.
    pub fn action(&self) -> EngineDeterministicAction {
        self.action
    }

    /// The checkout the step runs in.
    pub fn workspace(&self) -> &'a Path {
        self.workspace
    }

    /// The Git step to run.
    pub fn step(&self) -> &IntegrationStep<'a> {
        &self.step
    }

    /// The process-scoped identity of a step that records a commit. A rebase
    /// keeps each picked commit's author, so it sets only the committer. A
    /// merge creates a new commit, so Orbit is its author too. Neither writes
    /// repository Git identity.
    fn commit_identity_env(&self) -> Result<Vec<(&'static str, &'a str)>, OrbitError> {
        let (sets_author, subject) = match self.step {
            IntegrationStep::Rebase(_) => (false, "rebasing a delivery candidate"),
            IntegrationStep::MergeRemote { .. } => (true, "merging a remote delivery base"),
            _ => return Ok(Vec::new()),
        };
        let Some((name, email)) = self.committer else {
            return Err(OrbitError::Execution(format!(
                "{subject} requires the workspace committer identity"
            )));
        };
        let mut overrides = vec![("GIT_COMMITTER_NAME", name), ("GIT_COMMITTER_EMAIL", email)];
        if sets_author {
            overrides.extend([("GIT_AUTHOR_NAME", name), ("GIT_AUTHOR_EMAIL", email)]);
        }
        Ok(overrides)
    }

    pub fn execute(
        self,
        env: &orbit_common::EnvSnapshot,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError> {
        let overrides = self.commit_identity_env()?;
        orbit_exec::git::Command::new(env, self.workspace, &self.step.args(), self.timeout_ms)
            .run(&overrides)
    }
}

pub trait Integrator: Send + Sync {
    fn integrate(
        &self,
        request: IntegrationRequest<'_>,
    ) -> Result<orbit_exec::git::Outcome<String>, OrbitError>;
}
