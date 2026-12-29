//! Whether one auto-task schedule provably runs more often than another.

use chrono::{Days, NaiveDate};
use croner::{Cron, JobType};
use orbit_types::workflow::AutoTaskSchedule;

use crate::routines::cron_instant::CronInstant;
use crate::routines::due::parse_cron;

/// Days in one Gregorian cycle, after which dates and weekdays repeat.
const CALENDAR_CYCLE_DAYS: u64 = 146_097;

/// Whether `proposed` runs whenever `current` does, and more often.
///
/// The answer is `false` whenever that cannot be proved:
///
/// - another kind of trigger, a condition, or a changed `when:` guard;
/// - an interval that is zero or not shorter;
/// - a delivery trigger whose threshold is zero or not lower, or with any
///   other field changed;
/// - a cron expression that does not parse or has other than five fields, or
///   that drops a time or date of the current one, or adds no run;
/// - a change between a cron with one fixed daily time and any other, because
///   the two treat daylight-saving transitions differently.
#[must_use]
pub fn runs_more_often(current: &AutoTaskSchedule, proposed: &AutoTaskSchedule) -> bool {
    use AutoTaskSchedule::{Cron, Deliveries, Interval};

    if current.guard() != proposed.guard() {
        return false;
    }
    match (current, proposed) {
        (
            Interval {
                every_minutes: old, ..
            },
            Interval {
                every_minutes: new, ..
            },
        ) => *new > 0 && new < old,
        (
            Deliveries {
                deliveries_landed: old,
                ..
            },
            Deliveries {
                deliveries_landed: new,
                ..
            },
        ) => {
            let mut rest = new.clone();
            rest.threshold = old.threshold;
            new.threshold > 0 && new.threshold < old.threshold && rest == *old
        }
        (Cron { cron: old, .. }, Cron { cron: new, .. }) => {
            cron_runs_more_often(old, new).unwrap_or(false)
        }
        _ => false,
    }
}

/// `None` when either expression cannot be compared.
fn cron_runs_more_often(current: &str, proposed: &str) -> Option<bool> {
    let five_fields = |expression: &str| {
        (expression.split_whitespace().count() == 5)
            .then(|| parse_cron(expression).ok())
            .flatten()
    };
    let (old, new) = (five_fields(current)?, five_fields(proposed)?);
    let fixed = |cron: &Cron| cron.determine_job_type() == JobType::FixedTime;
    if fixed(&old) != fixed(&new) {
        return Some(false);
    }
    // A five-field expression is a set of times of day on a set of dates, so
    // each set is compared on its own.
    let at = |cron: &Cron, hour: u32, minute: u32| {
        Some(cron.pattern.hour_match(hour).ok()? && cron.pattern.minute_match(minute).ok()?)
    };
    let mut more_times = false;
    let mut shared = None;
    for hour in 0..24 {
        for minute in 0..60 {
            let (before, after) = (at(&old, hour, minute)?, at(&new, hour, minute)?);
            if before && !after {
                return Some(false);
            }
            more_times |= after && !before;
            if before {
                shared = Some((hour, minute));
            }
        }
    }
    let (hour, minute) = shared?;
    let first = NaiveDate::from_ymd_opt(2000, 1, 1)?;
    let (mut more_dates, mut fires) = (false, false);
    for day in 0..CALENDAR_CYCLE_DAYS {
        let date = first.checked_add_days(Days::new(day))?;
        let instant = CronInstant(date.and_hms_opt(hour, minute, 0)?.and_utc());
        let before = old.is_time_matching(&instant).ok()?;
        let after = new.is_time_matching(&instant).ok()?;
        if before && !after {
            return Some(false);
        }
        more_dates |= after && !before;
        fires |= after;
    }
    // An added time runs only if some date matches at all.
    Some(more_dates || (more_times && fires))
}
