//! Resampling: within-tier draws, whole-row draws of the peers behind each
//! escaped-regression expectation, and the noise scale calibration (§4.2).
//! Seeds are fixed so the same facts always give the same scales, intervals
//! and bands.

use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use super::measures::{ESCAPED_REGRESSIONS, MEASURE_COUNT, MEASURES, Observations, totals};
use crate::app::agent::score::{PeerDraw, PeerResample};
use crate::unit::statistics::{SplitMix64, percentile};

/// Draws per resample, for scales and for intervals alike.
pub(super) const DRAWS: usize = 1000;

/// The percentile of weekly estimates a scale is floored at.
const FLOOR_PERCENTILE: f64 = 10.0;

const CALIBRATION_SEED: u64 = 0x6f72_6269_745f_7261;

pub(super) const BOOTSTRAP_SEED: u64 = 0x6e6b_5f62_6f6f_7473;

/// Seeds the peer draws apart from the task draws.
pub(super) const PEER_SEED: u64 = 0x6e6b_5f70_6565_7273;

/// One implemented task as the ranking resamples it.
pub(super) struct Record {
    pub(super) tier: &'static str,
    pub(super) start: DateTime<Utc>,
    pub(super) observed: Observations,
    pub(super) escape: EscapeCell,
}

/// Where a task's escaped-regression expectation comes from.
#[derive(Clone, Copy)]
pub(super) struct EscapeCell {
    /// Its scorecard row, as a position among the model's [`EscapeRow`]s.
    pub(super) row: usize,
    /// Its bucket in that row's [`PeerResample`].
    pub(super) bucket: usize,
}

/// One scorecard row a model pools, with the peers behind its expectations.
pub(super) struct EscapeRow {
    /// The row's position among all the window's scorecard rows.
    pub(super) position: usize,
    pub(super) peers: Option<PeerResample>,
}

/// A model's escaped-regression expectations, redrawn over resampled peers.
pub(super) struct EscapeResample<'a> {
    rows: Vec<(&'a EscapeRow, Option<PeerDraw>)>,
}

impl<'a> EscapeResample<'a> {
    pub(super) fn new(rows: &'a [EscapeRow]) -> Self {
        let rows = rows
            .iter()
            .map(|row| {
                let draw = row
                    .peers
                    .as_ref()
                    .filter(|peers| !peers.peers.is_empty())
                    .map(PeerDraw::new);
                (row, draw)
            })
            .collect();
        Self { rows }
    }

    /// The expected escapes of `sample` under one draw of whole peer rows.
    /// Each row draws as many peers as it has from the one stream `seed`
    /// starts, skipping itself, so rows that share peers move together and a
    /// paired probability compares two models over one resampled fleet. A
    /// row without peers keeps its tasks' fixed expectations.
    pub(super) fn expected(&mut self, seed: u64, sample: &[&Record]) -> f64 {
        for (row, draw) in &mut self.rows {
            if let (Some(peers), Some(draw)) = (&row.peers, draw) {
                let mut rng = SplitMix64::seeded(seed);
                let rows = peers.peers.len() + 1;
                draw.draw(peers, || {
                    loop {
                        let index = rng.index(rows);
                        if index != row.position {
                            break index - usize::from(index > row.position);
                        }
                    }
                });
            }
        }
        sample
            .iter()
            .map(|record| {
                let (row, draw) = &self.rows[record.escape.row];
                match (&row.peers, draw) {
                    (Some(peers), Some(draw)) => draw.rate(peers, record.escape.bucket),
                    _ => MEASURES
                        .iter()
                        .zip(&record.observed)
                        .filter(|(measure, _)| measure.key == ESCAPED_REGRESSIONS)
                        .filter_map(|(_, observed)| observed.map(|(_, expected)| expected))
                        .sum(),
                }
            })
            .sum()
    }
}

/// One measure's calibrated scale and how it was reached.
#[derive(Clone, Default)]
pub(super) struct Calibrated {
    /// The deviation over the whole calibration window.
    pub(super) raw: Option<f64>,
    /// The 10th percentile of the weekly estimates.
    pub(super) floor: Option<f64>,
    pub(super) weekly: Vec<f64>,
    /// `max(raw, floor)`; `None` when the measure never varied.
    pub(super) scale: Option<f64>,
}

/// Records grouped by tier, the strata every resample draws within.
pub(super) fn by_tier<'a>(
    records: impl IntoIterator<Item = &'a Record>,
) -> BTreeMap<&'static str, Vec<&'a Record>> {
    let mut tiers: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for record in records {
        tiers.entry(record.tier).or_default().push(record);
    }
    tiers
}

/// Split `n` across tiers in proportion to `counts`, by largest remainder.
fn allocate(n: usize, counts: &BTreeMap<&'static str, Vec<&Record>>) -> Vec<(&'static str, usize)> {
    let total: usize = counts.values().map(Vec::len).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut shares: Vec<_> = counts
        .iter()
        .map(|(&tier, records)| {
            let exact = n as f64 * records.len() as f64 / total as f64;
            (tier, exact.floor() as usize, exact - exact.floor())
        })
        .collect();
    let assigned: usize = shares.iter().map(|share| share.1).sum();
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| shares[b].2.total_cmp(&shares[a].2).then(a.cmp(&b)));
    for &index in order.iter().cycle().take(n.saturating_sub(assigned)) {
        shares[index].1 += 1;
    }
    shares.into_iter().map(|(tier, n, _)| (tier, n)).collect()
}

/// Resample `per_tier` records from each tier with replacement.
pub(super) fn draw<'a>(
    rng: &mut SplitMix64,
    strata: &BTreeMap<&'static str, Vec<&'a Record>>,
    per_tier: &[(&'static str, usize)],
) -> Vec<&'a Record> {
    let mut sample = Vec::new();
    for &(tier, n) in per_tier {
        let Some(records) = strata.get(tier).filter(|records| !records.is_empty()) else {
            continue;
        };
        for _ in 0..n {
            sample.push(records[rng.index(records.len())]);
        }
    }
    sample
}

/// The standard deviation of each measure's residual over `DRAWS` samples
/// of `n_ref` records with the pool's tier mix. `None` for a measure no
/// draw gave units to.
fn reference_deviation(
    pool: &BTreeMap<&'static str, Vec<&Record>>,
    n_ref: usize,
    rng: &mut SplitMix64,
) -> [Option<f64>; MEASURE_COUNT] {
    let per_tier = allocate(n_ref, pool);
    let mut residuals: [Vec<f64>; MEASURE_COUNT] = Default::default();
    for _ in 0..DRAWS {
        let sample = draw(rng, pool, &per_tier);
        let observed = sample.into_iter().map(|record| &record.observed);
        for (index, total) in totals(observed).into_iter().enumerate() {
            if let Some(residual) = total.residual(&MEASURES[index]) {
                residuals[index].push(residual);
            }
        }
    }
    std::array::from_fn(|index| deviation(&residuals[index]))
}

fn deviation(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return None;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / (values.len() - 1) as f64;
    Some(variance.sqrt())
}

/// Calibrate every measure's noise scale from `records` (the whole fleet's
/// tasks in the calibration window, starting at `since`) for samples of
/// `n_ref` tasks.
pub(super) fn calibrate(
    records: &[&Record],
    since: DateTime<Utc>,
    n_ref: usize,
) -> [Calibrated; MEASURE_COUNT] {
    let mut rng = SplitMix64::seeded(CALIBRATION_SEED);
    let whole = reference_deviation(&by_tier(records.iter().copied()), n_ref, &mut rng);
    let mut weeks: BTreeMap<i64, Vec<&Record>> = BTreeMap::new();
    for &record in records {
        let week = (record.start - since).num_days().div_euclid(7);
        weeks.entry(week).or_default().push(record);
    }
    let weekly: Vec<[Option<f64>; MEASURE_COUNT]> = weeks
        .values()
        .map(|week| reference_deviation(&by_tier(week.iter().copied()), n_ref, &mut rng))
        .collect();
    std::array::from_fn(|index| {
        let mut estimates: Vec<f64> = weekly.iter().filter_map(|week| week[index]).collect();
        let floor = percentile(&mut estimates, FLOOR_PERCENTILE);
        let scale = match (whole[index], floor) {
            (Some(raw), Some(floor)) => Some(raw.max(floor)),
            (raw, floor) => raw.or(floor),
        }
        .filter(|scale| *scale > 0.0);
        Calibrated {
            raw: whole[index],
            floor,
            weekly: estimates,
            scale,
        }
    })
}
