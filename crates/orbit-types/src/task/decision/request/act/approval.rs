//! The approval table's vocabulary (operator acts §5): who releases an act,
//! whether a council reads the table at all, and what a council-approved
//! line runs with.

use serde::{Deserialize, Serialize};

/// Who releases an act: the operator's press, or a share of the council.
/// The operator's press is accepted whatever the table says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// The values a kind's table entry takes: a council threshold. The
    /// operator needs no entry: their press is always accepted.
    pub const TABLE_NAMES: &'static [&'static str] = &["single", "quorum", "all"];

    /// A table entry's threshold, or `None` for any other value.
    pub fn parse_table(raw: &str) -> Option<Self> {
        match raw {
            "single" => Some(Self::Single),
            "quorum" => Some(Self::Quorum),
            "all" => Some(Self::All),
            _ => None,
        }
    }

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

/// Whether a council reads the approval table: `acts.machine_approval`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineApproval {
    /// Every act waits for the operator and no council run starts.
    #[default]
    Off,
    /// A council ballots and its ballots are recorded, while the operator
    /// still decides.
    Shadow,
    /// A council's ballots release an act at the table's threshold.
    On,
}

impl MachineApproval {
    /// Every spelling, in order.
    pub const NAMES: &'static [&'static str] = &["off", "shadow", "on"];

    /// The mode a spelling names, or `None`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    /// The canonical spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

impl std::fmt::Display for MachineApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a council-approved `free_form` act runs with:
/// `acts.council_runs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CouncilRuns {
    /// The script profile, at `[acts.council_ceiling]`.
    #[default]
    Sandbox,
    /// No profile, as the operator's own press runs it: the bypass mode.
    Host,
}

impl CouncilRuns {
    /// Every spelling, in order.
    pub const NAMES: &'static [&'static str] = &["sandbox", "host"];

    /// The mode a spelling names, or `None`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "sandbox" => Some(Self::Sandbox),
            "host" => Some(Self::Host),
            _ => None,
        }
    }

    /// The canonical spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Host => "host",
        }
    }
}

impl std::fmt::Display for CouncilRuns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
