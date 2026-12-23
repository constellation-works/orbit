//! Pilots: the crew and model of the task-pilot run behind each task's
//! newest assessment, graded on the done tasks it assessed against the files
//! their landed commit changed.
//!
//! The unit is an assessed task: a done task whose newest pilot receipt was
//! written in the window, bulk and `no-diff-expected` tasks left out (see
//! [`crate::app::codebase::pilot_evidence`]). Recall, precision and
//! F1 grade the pilot's final selectors, and the filer's selectors from
//! before any pilot ran are the baseline the F1 lift is measured from. The
//! observed tier ranks the window's assessed tasks by total implementation
//! cost relative to their implementing model's median cost (for models with
//! at least two priced tasks and a positive median) and cuts the ranking in
//! the proportions the pilots assigned, so calibration measures within-model
//! ordering rather than crew-routing price gaps between models. Only placed
//! tasks support calibration; missing tiers, prices, a single recorded
//! implementing model across all attempts (including cross-model retries), or
//! within-model distributions are not misses. The term credits only agreement
//! above chance within each implementing model, and is withheld when no model's
//! assessed and observed tiers can pair differently. Cost is never a term.
//!
//! The warning terms grade every assessment, held or clean, by how it
//! settled ([`super::pilot_warnings`]), rated per 100 settled assessments
//! rather than per assessed task.

mod grade;
mod row;

use orbit_types::task::TaskComplexity;

use self::grade::Source;
use self::row::{header, rows};
use super::RoleSpec;
use super::pilot_warnings::{CONFIRMED, DISMISSED, MISSED, SETTLED_UNIT};
use crate::app::agent::score::Term;

pub(in crate::app::agent) use grade::{Graded, grade_all};
pub(in crate::app::agent) use row::costly_charge_detail;

pub(super) const ROLE: RoleSpec = RoleSpec {
    unit: "assessed tasks",
    terms: TERMS,
    term_units: &[
        ("tier_calibration", "placed tasks"),
        (CONFIRMED, SETTLED_UNIT),
        (DISMISSED, SETTLED_UNIT),
        (MISSED, SETTLED_UNIT),
    ],
    rows: Some(rows),
    header: Some(header),
};

const TERMS: &[Term] = &[
    Term {
        key: "f1_lift",
        label: "F1 lift",
        weight: 1.0,
        definition: concat!(
            "F1 points gained over the filer's own selectors from before any pilot ran, per ",
            "task.",
        ),
        group: "credit",
    },
    Term {
        key: "tier_calibration",
        label: "Tier calibration",
        weight: 0.25,
        definition: concat!(
            "Placed tasks whose assessed complexity matches their observed tier, beyond the ",
            "number chance would match, per 100 placed tasks; negative below chance. Chance is ",
            "worked out within each implementing model from its assessed and observed tier ",
            "counts. The observed tier ranks tasks by implementation cost relative to ",
            "their implementing model's median cost, removing crew-routing price gaps between ",
            "models. Tasks without a tier, a priced implementation, a single recorded implementing ",
            "model across all attempts (excluding cross-model retries), or a model with at least ",
            "two priced tasks and a positive median are unmeasured. Equal ratios spanning a tier ",
            "boundary are also unmeasured; below the requested minimum placement support this term ",
            "is provisional and not scored. It is withheld when no implementing model carries two ",
            "or more assessed tiers and two or more observed tiers, with one tier in both, among the ",
            "placed tasks: a model whose tiers cannot pair differently agrees exactly as often as ",
            "chance however its tasks pair.",
        ),
        group: "credit",
    },
    Term {
        key: CONFIRMED,
        label: "Confirmed warnings",
        weight: 3.0,
        definition: concat!(
            "Held assessments proved right: before approval someone other than the pilot edited ",
            "the description or acceptance criteria, or the task was rejected or archived; or an ",
            "unedited approval's delivery then blocked or was rejected.",
        ),
        group: "credit",
    },
    Term {
        key: DISMISSED,
        label: "Dismissed warnings",
        weight: -1.0,
        definition: concat!(
            "Held assessments overridden as harmless: approved with no field edit by anyone ",
            "other than the pilot, then done with no block.",
        ),
        group: "problem",
    },
    Term {
        key: MISSED,
        label: "Missed scope blocks",
        weight: -3.0,
        definition: concat!(
            "Clean assessments whose task was promoted, then blocked on a decision blocked-task ",
            "triage proposed. Reads 0 while no triage record is in the window; the payload's ",
            "sources say so.",
        ),
        group: "problem",
    },
    Term {
        key: "costly_misses",
        label: "Costly misses",
        weight: -1.0,
        definition: concat!(
            "Landed files no pilot selector covered that a base-conflict block or a refused lock ",
            "request of the task named.",
        ),
        group: "problem",
    },
];

/// The tiers a pilot assigns, cheapest first; `unassessed` is no tier.
const TIERS: [TaskComplexity; 4] = [
    TaskComplexity::Low,
    TaskComplexity::Medium,
    TaskComplexity::Hard,
    TaskComplexity::XHard,
];

/// Sources whose CLI help, CLI output and MCP tool goldens are regenerated
/// from: a golden counts as covered when a selector reaches one of them.
const CLI_MCP_SOURCES: &[&str] = &[
    "crates/orbit-cli/src/",
    "crates/orbit-mcp/src/",
    "crates/orbit-tools/src/",
    "crates/orbit-common/src/governance/",
];

/// Generated or mirrored outputs, by path prefix (a trailing `/`) or exact
/// path. A landed output counts as covered when a selector covers its source.
const DERIVED: &[(&str, Source)] = &[
    (
        "plugin/skills/",
        Source::Mirror("crates/orbit-core/assets/skills/"),
    ),
    (
        "crates/orbit-cli/tests/help_goldens/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    (
        "crates/orbit-cli/tests/output_goldens/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    (
        "crates/orbit-cli/tests/snapshots/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    ("docs/INDEX.md", Source::Within(&["docs/"])),
    ("docs/design/FEATURES.md", Source::Within(&["docs/"])),
];
