//! Interpret an observed landing against the reviewed base tree.

use orbit_types::workflow::automation::SourceRevision;

/// What a managed landing looks like against the reviewed candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedFacts {
    /// The integration branch immediately before the landing span.
    pub base_at_landing: SourceRevision,
    pub is_candidate_commit: bool,
    pub parents: usize,
    pub span_commits: usize,
}

pub(in crate::executor::automation::vcs) struct Landing {
    pub(in crate::executor::automation::vcs) is_candidate_commit: bool,
    pub(in crate::executor::automation::vcs) parents: usize,
    pub(in crate::executor::automation::vcs) commits: usize,
}

impl Landing {
    /// A replay needs the whole reviewed span. Otherwise the caller must
    /// supply the actual first parent for a single landing commit.
    pub(in crate::executor::automation::vcs) fn replayed(
        &self,
        base: Option<SourceRevision>,
        reviewed_tree: &str,
    ) -> Option<LandedFacts> {
        let base = base?;
        let possible = self.is_candidate_commit || (self.parents <= 1 && self.commits > 1);
        (possible && base.tree == reviewed_tree).then_some(self.facts(base, self.commits))
    }

    pub(in crate::executor::automation::vcs) fn single(
        &self,
        parent: SourceRevision,
    ) -> LandedFacts {
        self.facts(parent, 1)
    }

    fn facts(&self, base_at_landing: SourceRevision, span_commits: usize) -> LandedFacts {
        LandedFacts {
            base_at_landing,
            is_candidate_commit: self.is_candidate_commit,
            parents: self.parents,
            span_commits,
        }
    }
}
