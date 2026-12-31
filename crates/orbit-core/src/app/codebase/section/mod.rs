//! The six path rankings of the codebase view, computed from scan facts for
//! one window, minimum support and rollup, and the paths several of them
//! share.
//!
//! Every ranking is a rate over distinct tasks (or requesting identities for
//! contention, reservations for coupling) with its numerator and denominator,
//! so a popular file does not lead merely because many tasks touch it. Rows whose denominator is below
//! the minimum support are omitted and counted in `below_support`.
//!
//! Each section's `coverage` reconciles its records with its population and
//! its listed rows with every path found. One record counts under every path
//! it touched, so the paths overlap and never sum to a total.
//!
//! The Regressions ranking counts a regressed task against the paths its
//! `regression_from` links record as `regression.sites`, not against its
//! whole footprint; links without sites are reported as `unsited`.
//!
//! Each ranking's rows come from one builder that also keeps what stands
//! behind every numerator, so the per-path detail reads the counts the
//! rankings rank.

mod blocked;
mod coupling;
mod footprint;
mod locks;
mod regressions;
mod rejected;
mod rollup;

use chrono::{DateTime, Utc};
use orbit_common::fs::selector::Selector;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::FigureCoverage;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use super::fact::{
    ACTOR_KINDS, Anchor, Block, BlockCause, CodebaseFacts, INFRA_CAUSES, ReservationFacts,
    TaskFacts,
};
use super::lock_wait::{WaitEpisode, wait_episodes, wait_summary};
use super::regression::{RegressionFilter, RegressionLink};

pub(in crate::app::codebase) use blocked::{blocked_rows, rank_blocked};
pub(in crate::app::codebase) use coupling::coupling_pairs;
pub(in crate::app::codebase) use footprint::footprint_rows;
pub(in crate::app::codebase) use locks::{lock_rows, lock_tally};
pub(in crate::app::codebase) use regressions::{regressed_fields, regression_rows, site_entries};
pub(in crate::app::codebase) use rejected::rejected_rows;
pub(in crate::app::codebase) use rollup::{
    BELOW_SUPPORT, LARGE_FOOTPRINT_CAP, Params, ROW_LIMIT, ROW_LIMIT_CUT, Rollup, RowEvidence,
    Tally, all_sections, merge, rank, rate_fields,
};
