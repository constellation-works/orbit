//! Render the recorded forecast without recalculating or reserving admission.

use chrono::{DateTime, Utc};
use orbit_core::app::drain::{ReadinessForecast, ReadinessForecastHeadroom};
use orbit_types::workflow::{DrainAdmissionForecast, ForecastPeak, GapFitHeadMiss, GapFitSkip};

use super::format::format_duration;
use crate::output::common::timestamp::short_utc;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Why a candidate the starvation guard holds waits: it has no miss of its own.
const STARVATION_WAIT: &str = "waiting for protected queue head to fit (starvation guard)";

/// The drain whose passes recorded a forecast, for labelling one that is
/// history rather than this pass's.
pub(super) struct ForecastOrigin<'a> {
    pub(super) run_id: Option<&'a str>,
    /// The drain has ended, so even its latest pass is history.
    pub(super) ended: bool,
    /// No drain, local or pull, is live in this workspace. `false` when the
    /// caller cannot tell.
    pub(super) none_live: bool,
}

/// A recorded forecast and, when the reader judged it, the headroom it left.
#[derive(Clone, Copy)]
pub(super) struct ForecastView<'a> {
    forecast: &'a DrainAdmissionForecast,
    headroom: Option<&'a ReadinessForecastHeadroom>,
}

impl<'a> ForecastView<'a> {
    /// A forecast as the drain recorded it, with no headroom beside it.
    pub(super) fn recorded(forecast: &'a DrainAdmissionForecast) -> Self {
        Self {
            forecast,
            headroom: None,
        }
    }
}

impl<'a> From<&'a ReadinessForecast> for ForecastView<'a> {
    fn from(view: &'a ReadinessForecast) -> Self {
        Self {
            forecast: &view.forecast,
            headroom: Some(&view.headroom),
        }
    }
}

pub(super) fn admission_lines(
    current: Option<ForecastView<'_>>,
    last_built: Option<ForecastView<'_>>,
    origin: &ForecastOrigin<'_>,
    mut title: impl FnMut(&str) -> Option<String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    // A finished drain's last pass is retained history like an older pass's
    // forecast: an operator must not read its peaks as the host's load now.
    let built_at = |view: Option<ForecastView<'_>>| view.and_then(|view| view.forecast.forecast_at);
    let current_at = built_at(current);
    // The older forecast is shown only when this pass built none.
    let previous = last_built
        .zip(built_at(last_built))
        .filter(|_| current_at.is_none());
    if let Some(view) = current {
        let line = admission_line(view.forecast, &mut title);
        match current_at.filter(|_| origin.ended) {
            Some(at) => lines.push(retained_line(at, &line, origin)),
            None if previous.is_none() => lines.push(line),
            None => {}
        }
        // This sentence claims admission is blocked now. Keep it only for a
        // live current pass, never for a terminal drain or a pass showing
        // older history.
        if !origin.ended && previous.is_none() {
            lines.extend(stuck_head_line(view.forecast, &mut title));
        }
    }
    if let Some((view, at)) = previous {
        if lines.is_empty() {
            lines.push("Admission: no forecast built this pass".to_string());
        }
        let line = admission_line(view.forecast, &mut title);
        lines.push(retained_line(at, &line, origin));
    }
    if current_at.is_some() {
        lines.extend(
            current
                .into_iter()
                .flat_map(|view| peak_lines(view, origin.ended)),
        );
    } else {
        lines.extend(
            last_built
                .into_iter()
                .flat_map(|view| peak_lines(view, true)),
        );
    }
    lines
}

/// `Last forecast <at> (<age> ago, from drain <run>[, which has ended][; no
/// drain is live]): <decisions>`.
fn retained_line(at: DateTime<Utc>, line: &str, origin: &ForecastOrigin<'_>) -> String {
    let age = Utc::now().signed_duration_since(at);
    let ms = u64::try_from(age.num_milliseconds()).unwrap_or(0);
    let mut context = vec![format!("{} ago", format_duration(Some(ms)))];
    if let Some(run_id) = origin.run_id {
        let ended = if origin.ended {
            ", which has ended"
        } else {
            ""
        };
        context.push(format!("from drain {run_id}{ended}"));
    }
    let mut context = context.join(", ");
    if origin.none_live {
        context.push_str("; no drain is live");
    }
    format!(
        "Last forecast {} ({context}): {}",
        short_utc(at),
        line.trim_start_matches("Admission: ")
    )
}

/// `ORB-12 "title"`, or the bare ID when its title is unreadable.
fn task_name(task_id: &str, title: &mut impl FnMut(&str) -> Option<String>) -> String {
    match title(task_id) {
        Some(title) => format!("{task_id} \"{title}\""),
        None => task_id.to_string(),
    }
}

fn admission_line(
    forecast: &DrainAdmissionForecast,
    mut title: impl FnMut(&str) -> Option<String>,
) -> String {
    let label = if forecast.mode == "shadow" {
        "forecast (shadow; hypothetical)"
    } else {
        "forecast"
    };
    let mut decisions = Vec::new();
    if forecast.forecast_at.is_none() {
        decisions.push("no forecast built this pass".to_string());
    } else {
        decisions.push(format!("{} candidate(s) fit", forecast.admitted.len()));
        for admitted in &forecast.admitted {
            let name = task_name(&admitted.task_id, &mut title);
            decisions.push(format!("admitted {name}"));
        }
    }
    for skipped in &forecast.skipped {
        let name = task_name(&skipped.task_id, &mut title);
        decisions.push(format!("skipped {name} ({})", skip_detail(skipped)));
    }
    if let Some(head) = forecast.head.as_ref().filter(|head| head.protected) {
        let name = task_name(&head.task_id, &mut title);
        decisions.push(format!("starvation guard protects {name}"));
    }
    format!("Admission: {label} — {}", decisions.join("; "))
}

/// The head the starvation guard has protected over 20 passes without a
/// better miss, while it is still the head.
fn stuck_head_line(
    forecast: &DrainAdmissionForecast,
    mut title: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let head = forecast.head.as_ref()?;
    let stall = head.stall.as_ref().filter(|stall| stall.stuck)?;
    let name = task_name(&head.task_id, &mut title);
    let label = if forecast.mode == "shadow" {
        "Stuck head (shadow; hypothetical)"
    } else {
        "Stuck head"
    };
    Some(format!(
        "{label}: {name} — {} has not improved over {} protected passes since {}; nothing behind it is admitted until it fits.",
        head_miss_detail(head.miss.as_ref()),
        stall.passes,
        short_utc(stall.since),
    ))
}

/// Where the head missed, and the profile and baseline it was judged against.
fn head_miss_detail(miss: Option<&GapFitHeadMiss>) -> String {
    let Some(miss) = miss else {
        return format!("{STARVATION_WAIT} (profile none; resource baseline unmeasured)");
    };
    let profile = match miss.profile_key.as_deref() {
        Some(key) => format!("profile {key} via {}", miss.profile_source),
        None => format!("profile {}", miss.profile_source),
    };
    let baseline = miss.baseline_percent.map_or_else(
        || "unmeasured".to_string(),
        |percent| format!("{percent:.0}%"),
    );
    format!(
        "{} ({profile}; {} baseline {baseline})",
        miss_text(&miss.resource, miss.percent, miss.minute),
        miss.resource,
    )
}

fn miss_text(resource: &str, percent: f64, minute: u32) -> String {
    format!("{resource} {percent:.0}% at +{minute}m")
}

// Derive the explanation from structured fields rather than the persisted
// detail, whose starvation wording would name the head a second time.
pub(super) fn skip_detail(skipped: &GapFitSkip) -> String {
    match (skipped.resource.as_deref(), skipped.percent, skipped.minute) {
        (Some(resource), Some(percent), Some(minute)) => miss_text(resource, percent, minute),
        _ => STARVATION_WAIT.to_string(),
    }
}

/// Peaks of a retained forecast are labelled `Last forecast peak:` so they
/// do not read as the host's load now.
fn peak_lines(view: ForecastView<'_>, retained: bool) -> Vec<String> {
    let label = if retained {
        "Last forecast peak"
    } else {
        "Forecast peak"
    };
    let line = |resource: &str, unit: &str, scale: f64, peak: &ForecastPeak, room: Option<f64>| {
        let percent = peak.percent.map_or_else(
            || " (host capacity unknown)".to_string(),
            |percent| format!(" ({percent:.1}%)"),
        );
        let headroom = if view.headroom.is_some() {
            let room = room.map_or_else(
                || "unknown".to_string(),
                |room| format!("{room:.1} percentage points under current admission limit"),
            );
            format!("; headroom: {room}")
        } else {
            String::new()
        };
        format!(
            "{label}: {resource} {:.1} {unit}{percent} at +{}m{headroom}.",
            peak.value / scale,
            peak.minute
        )
    };
    let cpu = view.forecast.cpu_peak.as_ref().map(|peak| {
        let room = view.headroom.and_then(|room| room.cpu_percent);
        line("cpu", "cores", 1.0, peak, room)
    });
    // Memory is recorded in bytes and shown in GiB, as `run profiles` does.
    let memory = view.forecast.memory_peak.as_ref().map(|peak| {
        let room = view.headroom.and_then(|room| room.memory_percent);
        line("memory", "GiB", GIB, peak, room)
    });
    cpu.into_iter().chain(memory).collect()
}
