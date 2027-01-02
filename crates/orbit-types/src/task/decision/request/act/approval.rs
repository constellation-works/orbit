//! Who releases an act (operator acts §5): the operator or the whole council.
//! Requests recorded before councils had to agree also carry a share of one.

use serde::{Deserialize, Serialize};

/// Who releases an act: the operator's press, or the council. A council seated
/// now always needs [`Self::All`]; [`Self::Single`] and [`Self::Quorum`] are
/// read from older requests only. The operator's press is always accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActApproval {
    /// One press of the operator's.
    Operator,
    /// One council member approves and none declines.
    Single,
    /// A majority of the council approves.
    Quorum,
    /// Every council member approves.
    All,
}

impl ActApproval {
    /// The canonical spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Single => "single",
            Self::Quorum => "quorum",
            Self::All => "all",
        }
    }
}

impl std::fmt::Display for ActApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
